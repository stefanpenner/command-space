pub mod hotkey;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{define_class, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSApplication,
    NSApplicationActivationPolicy, NSBackingStoreType, NSButton, NSColor, NSControl,
    NSControlTextEditingDelegate, NSEvent, NSEventModifierFlags, NSFloatingWindowLevel,
    NSFocusRingType, NSFont, NSFontWeightMedium, NSFontWeightRegular, NSImage, NSImageScaling,
    NSImageView, NSMenu, NSMenuItem, NSPanel, NSResponder, NSScreen, NSTextAlignment, NSTextField,
    NSTextFieldDelegate, NSTextView, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowDelegate, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{NSNotification, NSPoint, NSRect, NSSize, NSString, NSURL};
use objc2_quartz_core::CATransaction;

use crate::core::frecency::{default_frecency_path, load_frecency, save_frecency};
use crate::core::{AppEntry, Effect, Event, LauncherMachine};
use crate::macos::hotkey::{register_global_hotkey, HotkeyHandle, HotkeyPreset};
use crate::scanner::{
    default_app_dirs, default_catalog_cache_path, dir_fingerprint, load_catalog_cache,
    save_catalog_cache, scan_applications,
};

const PANEL_WIDTH: f64 = 560.0;
const HEADER_HEIGHT: f64 = 54.0;
const DIVIDER_HEIGHT: f64 = 0.5;
const LIST_PADDING: f64 = 8.0;
const ROW_STRIDE: f64 = 40.0;
const ROW_HEIGHT: f64 = 38.0;
const ICON_SIZE: f64 = 20.0;
const MAX_VISIBLE_ROWS: usize = 8;
const CORNER_RADIUS: f64 = 12.0;

fn rgb(r: u8, g: u8, b: u8, a: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
        a,
    )
}

fn white(a: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, a)
}

// ---------------------------------------------------------------------------
// Custom borderless NSPanel subclass that can become key window
// ---------------------------------------------------------------------------

define_class!(
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CommandSpacePanel"]
    struct LauncherPanel;

    impl LauncherPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::from(self);
            dispatch_event(mtm, Event::Escape);
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let mods = event.modifierFlags()
                & (NSEventModifierFlags::Command
                    | NSEventModifierFlags::Shift
                    | NSEventModifierFlags::Option
                    | NSEventModifierFlags::Control);

            if mods.contains(NSEventModifierFlags::Command)
                && !mods.contains(NSEventModifierFlags::Option)
                && !mods.contains(NSEventModifierFlags::Control)
            {
                if let Some(chars) = event.charactersIgnoringModifiers() {
                    let key = chars.to_string().to_ascii_lowercase();
                    let shift = mods.contains(NSEventModifierFlags::Shift);
                    let action = match (key.as_str(), shift) {
                        ("a", false) => Some(sel!(selectAll:)),
                        ("c", false) => Some(sel!(copy:)),
                        ("v", false) => Some(sel!(paste:)),
                        ("x", false) => Some(sel!(cut:)),
                        ("z", false) => Some(sel!(undo:)),
                        ("z", true) => Some(sel!(redo:)),
                        _ => None,
                    };
                    if let Some(sel) = action {
                        let mtm = MainThreadMarker::from(self);
                        let app = NSApplication::sharedApplication(mtm);
                        if unsafe { app.sendAction_to_from(sel, None, Some(self)) } {
                            return objc2::runtime::Bool::YES;
                        }
                    }
                }
            }
            unsafe { objc2::msg_send![super(self), performKeyEquivalent: event] }
        }
    }
);

// ---------------------------------------------------------------------------
// Combined window + text field + row click delegate
// ---------------------------------------------------------------------------

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CommandSpaceDelegate"]
    struct LauncherDelegate;

    unsafe impl NSObjectProtocol for LauncherDelegate {}

    unsafe impl NSWindowDelegate for LauncherDelegate {
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _notification: &NSNotification) {
            let mtm = MainThreadMarker::from(self);
            let resign_info = CONTROLLER.with(|cell| {
                let borrow = cell.try_borrow().ok()?;
                let ctrl = borrow.as_ref()?;
                if ctrl.panel.isKeyWindow() {
                    return None;
                }
                Some(ctrl.active_show_epoch)
            });
            if let Some(show_epoch) = resign_info {
                dispatch_event(mtm, Event::ResignKey { show_epoch });
            }
        }
    }

    unsafe impl NSControlTextEditingDelegate for LauncherDelegate {
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, _notification: &NSNotification) {
            let mtm = MainThreadMarker::from(self);
            let text = CONTROLLER.with(|cell| {
                cell.try_borrow()
                    .ok()?
                    .as_ref()
                    .map(|c| c.search_field.stringValue().to_string())
            });
            if let Some(query) = text {
                dispatch_event(mtm, Event::QueryChanged(query));
            }
        }

        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn control_text_view_do_command_by_selector(
            &self,
            _control: &NSControl,
            _text_view: &NSTextView,
            command_selector: Sel,
        ) -> bool {
            let mtm = MainThreadMarker::from(self);
            let name = command_selector.name();
            if name == c"moveUp:" || name == c"insertBacktab:" {
                dispatch_event(mtm, Event::MoveUp);
                true
            } else if name == c"moveDown:" || name == c"insertTab:" {
                dispatch_event(mtm, Event::MoveDown);
                true
            } else if name == c"insertNewline:" || name == c"insertNewlineIgnoringFieldEditor:" {
                dispatch_event(mtm, Event::Confirm);
                true
            } else if name == c"cancelOperation:" {
                dispatch_event(mtm, Event::Escape);
                true
            } else {
                false
            }
        }
    }

    unsafe impl NSTextFieldDelegate for LauncherDelegate {}

    impl LauncherDelegate {
        #[unsafe(method(rowClicked:))]
        fn row_clicked(&self, sender: &NSButton) {
            let mtm = MainThreadMarker::from(self);
            let row_idx = sender.tag();
            if row_idx < 0 {
                return;
            }
            let abs_idx = CONTROLLER.with(|cell| {
                cell.try_borrow()
                    .ok()?
                    .as_ref()
                    .map(|c| c.scroll_offset + (row_idx as usize))
            });
            if let Some(idx) = abs_idx {
                dispatch_event(mtm, Event::SelectAndConfirm(idx));
            }
        }
    }
);

/// Pre-allocated palette objects so `render()` performs zero color allocations.
struct ThemePalette {
    sel_bg: Retained<NSColor>,
    sel_border: Retained<NSColor>,
    clear_bg: Retained<NSColor>,
    title_selected: Retained<NSColor>,
    title_normal: Retained<NSColor>,
    sub_selected: Retained<NSColor>,
    sub_normal: Retained<NSColor>,
}

impl ThemePalette {
    fn starlift() -> Self {
        Self {
            sel_bg: white(0.055),
            sel_border: white(0.08),
            clear_bg: NSColor::clearColor(),
            title_selected: rgb(244, 244, 246, 1.0), // StarLift --fg
            title_normal: rgb(196, 200, 212, 1.0),
            sub_selected: rgb(161, 164, 178, 1.0), // StarLift --muted
            sub_normal: rgb(113, 117, 132, 0.72),  // StarLift --dim
        }
    }
}

struct RowWidgets {
    container: Retained<NSView>,
    accent_bar: Retained<NSView>,
    icon: Retained<NSImageView>,
    title: Retained<NSTextField>,
    subtitle: Retained<NSTextField>,
    button: Retained<NSButton>,
    // Cached state for minimal-diff rendering
    displayed_id: Option<String>,
    displayed_has_icon: bool,
    displayed_selected: bool,
    displayed_visible: bool,
    displayed_y: f64,
}

struct Controller {
    machine: LauncherMachine,
    frecency_path: Option<PathBuf>,
    palette: ThemePalette,
    panel: Retained<LauncherPanel>,
    root_view: Retained<NSView>,
    header_bg: Retained<NSView>,
    top_sheen: Retained<NSView>,
    search_field: Retained<NSTextField>,
    divider: Retained<NSView>,
    rows: Vec<RowWidgets>,
    _delegate: Retained<LauncherDelegate>,
    _hotkey: Option<HotkeyHandle>,
    icon_cache: HashMap<String, Retained<NSImage>>,
    active_show_epoch: u64,
    scroll_offset: usize,
    anchor_top_y: f64,
    anchor_x: f64,
    // Cached geometry to avoid redundant WindowServer resizes
    last_anchor_x: f64,
    last_anchor_top_y: f64,
    last_height: f64,
}

thread_local! {
    static CONTROLLER: RefCell<Option<Controller>> = const { RefCell::new(None) };
    static PENDING_EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
    static DISPATCHING: Cell<bool> = const { Cell::new(false) };
}

static SCAN_VERSION: AtomicU64 = AtomicU64::new(1);

fn on_hotkey_pressed() {
    if let Some(mtm) = MainThreadMarker::new() {
        dispatch_event(mtm, Event::HotkeyPressed);
    }
}

fn dispatch_event(mtm: MainThreadMarker, event: Event) {
    PENDING_EVENTS.with(|q| q.borrow_mut().push_back(event));

    let already_running = DISPATCHING.with(|flag| {
        if flag.get() {
            true
        } else {
            flag.set(true);
            false
        }
    });
    if already_running {
        return;
    }

    loop {
        let next = PENDING_EVENTS.with(|q| q.borrow_mut().pop_front());
        let Some(ev) = next else {
            break;
        };

        let effects = CONTROLLER.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let Some(ctrl) = borrow.as_mut() else {
                return Vec::new();
            };
            ctrl.machine.handle(ev)
        });

        for effect in effects {
            execute_effect(mtm, effect);
        }
    }

    DISPATCHING.with(|flag| flag.set(false));
}

fn execute_effect(mtm: MainThreadMarker, effect: Effect) {
    match effect {
        Effect::ShowPanel { show_epoch } => {
            let handles = CONTROLLER.with(|cell| {
                let mut borrow = cell.borrow_mut();
                let ctrl = borrow.as_mut()?;
                ctrl.prepare_show(mtm, show_epoch);
                Some((ctrl.panel.clone(), ctrl.search_field.clone()))
            });
            if let Some((panel, search_field)) = handles {
                let empty = NSString::from_str("");
                search_field.setStringValue(&empty);
                let app = NSApplication::sharedApplication(mtm);
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
                panel.makeKeyAndOrderFront(None);
                let _ = panel.makeFirstResponder(Some(&search_field));
            }
        }
        Effect::HidePanel {
            restore_previous_app,
        } => {
            let panel = CONTROLLER.with(|cell| {
                cell.borrow().as_ref().map(|ctrl| ctrl.panel.clone())
            });
            if let Some(panel) = panel {
                panel.orderOut(None);
                if restore_previous_app {
                    let app = NSApplication::sharedApplication(mtm);
                    app.hide(None);
                }
            }
        }
        Effect::Render => {
            CONTROLLER.with(|cell| {
                if let Some(ctrl) = cell.borrow_mut().as_mut() {
                    ctrl.render(mtm);
                }
            });
        }
        Effect::LaunchApp(app) => {
            launch_app_direct(&app);
        }
        Effect::PersistFrecency => {
            let snapshot = CONTROLLER.with(|cell| {
                cell.borrow().as_ref().and_then(|ctrl| {
                    ctrl.frecency_path
                        .clone()
                        .map(|p| (p, ctrl.machine.frecency().clone()))
                })
            });
            if let Some((path, map)) = snapshot {
                std::thread::spawn(move || {
                    let _ = save_frecency(&path, &map);
                });
            }
        }
    }
}

/// Direct in-process LaunchServices launch via NSWorkspace (no fork/exec overhead).
fn launch_app_direct(app: &AppEntry) {
    let ws = NSWorkspace::sharedWorkspace();
    let path_str = NSString::from_str(&app.path.to_string_lossy());
    let url = NSURL::fileURLWithPath(&path_str);
    let _ = ws.openURL(&url);
}

/// Attaches a hidden standard Edit menu so Cmd+A, Cmd+C, Cmd+V, Cmd+X, Cmd+Z,
/// and Shift+Cmd+Z route natively to the NSTextField field editor.
fn install_edit_menu(mtm: MainThreadMarker, app: &NSApplication) {
    let main_menu = NSMenu::new(mtm);

    let edit_menu_item = NSMenuItem::new(mtm);
    let edit_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("Edit"));

    let add_item = |title: &str, action: Sel, key: &str, extra_mods: NSEventModifierFlags| {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            )
        };
        if !extra_mods.is_empty() {
            item.setKeyEquivalentModifierMask(NSEventModifierFlags::Command | extra_mods);
        }
        edit_menu.addItem(&item);
    };

    add_item("Undo", sel!(undo:), "z", NSEventModifierFlags::empty());
    add_item("Redo", sel!(redo:), "z", NSEventModifierFlags::Shift);
    add_item("Cut", sel!(cut:), "x", NSEventModifierFlags::empty());
    add_item("Copy", sel!(copy:), "c", NSEventModifierFlags::empty());
    add_item("Paste", sel!(paste:), "v", NSEventModifierFlags::empty());
    add_item("Select All", sel!(selectAll:), "a", NSEventModifierFlags::empty());

    edit_menu_item.setSubmenu(Some(&edit_menu));
    main_menu.addItem(&edit_menu_item);
    app.setMainMenu(Some(&main_menu));
}

impl Controller {
    fn compute_height(visible_rows: usize) -> f64 {
        if visible_rows == 0 {
            HEADER_HEIGHT
        } else {
            HEADER_HEIGHT
                + DIVIDER_HEIGHT
                + LIST_PADDING
                + (visible_rows as f64) * ROW_STRIDE
                + LIST_PADDING
        }
    }

    fn prepare_show(&mut self, mtm: MainThreadMarker, show_epoch: u64) {
        self.active_show_epoch = show_epoch;
        self.scroll_offset = 0;

        let mouse = NSEvent::mouseLocation();
        let screens = NSScreen::screens(mtm);
        let screen = screens
            .iter()
            .find(|s| {
                let f = s.frame();
                mouse.x >= f.origin.x
                    && mouse.x <= f.origin.x + f.size.width
                    && mouse.y >= f.origin.y
                    && mouse.y <= f.origin.y + f.size.height
            })
            .or_else(|| NSScreen::mainScreen(mtm));

        if let Some(screen) = screen {
            let vf = screen.visibleFrame();
            self.anchor_x = (vf.origin.x + (vf.size.width - PANEL_WIDTH) / 2.0).round();
            self.anchor_top_y = (vf.origin.y + vf.size.height * 0.78).round();
        } else {
            self.anchor_x = 400.0;
            self.anchor_top_y = 700.0;
        }

        self.render(mtm);
    }

    fn warm_icon_batch(&mut self, apps: &[Arc<AppEntry>]) -> bool {
        let ws = NSWorkspace::sharedWorkspace();
        let mut added_any = false;
        for app in apps {
            if self.icon_cache.contains_key(&app.id) {
                continue;
            }
            let path_str = NSString::from_str(&app.path.to_string_lossy());
            let icon = ws.iconForFile(&path_str);
            icon.setSize(NSSize::new(ICON_SIZE, ICON_SIZE));
            self.icon_cache.insert(app.id.clone(), icon);
            added_any = true;
        }
        added_any
    }

    fn render(&mut self, _mtm: MainThreadMarker) {
        // Disable Core Animation's 250ms implicit transitions so every keystroke
        // and arrow movement snaps cleanly in a single frame.
        CATransaction::begin();
        CATransaction::setDisableActions(true);

        let total = self.machine.results().len();
        let visible_count = total.min(MAX_VISIBLE_ROWS);

        if let Some(sel) = self.machine.selected_idx() {
            if sel < self.scroll_offset {
                self.scroll_offset = sel;
            } else if sel >= self.scroll_offset + MAX_VISIBLE_ROWS {
                self.scroll_offset = sel + 1 - MAX_VISIBLE_ROWS;
            }
            if total > MAX_VISIBLE_ROWS && self.scroll_offset + MAX_VISIBLE_ROWS > total {
                self.scroll_offset = total - MAX_VISIBLE_ROWS;
            }
        } else {
            self.scroll_offset = 0;
        }

        let height = Self::compute_height(visible_count);
        let geometry_changed = (height - self.last_height).abs() > 0.01
            || (self.anchor_x - self.last_anchor_x).abs() > 0.01
            || (self.anchor_top_y - self.last_anchor_top_y).abs() > 0.01;

        if geometry_changed {
            self.last_height = height;
            self.last_anchor_x = self.anchor_x;
            self.last_anchor_top_y = self.anchor_top_y;

            let frame = NSRect::new(
                NSPoint::new(self.anchor_x, self.anchor_top_y - height),
                NSSize::new(PANEL_WIDTH, height),
            );
            self.panel.setFrame_display(frame, false);
            self.root_view.setFrame(NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(PANEL_WIDTH, height),
            ));
            self.header_bg.setFrame(NSRect::new(
                NSPoint::new(0.0, height - HEADER_HEIGHT),
                NSSize::new(PANEL_WIDTH, HEADER_HEIGHT),
            ));
            self.top_sheen.setFrame(NSRect::new(
                NSPoint::new(CORNER_RADIUS, height - 1.0),
                NSSize::new(PANEL_WIDTH - CORNER_RADIUS * 2.0, 0.5),
            ));
            self.search_field.setFrame(NSRect::new(
                NSPoint::new(18.0, height - 39.0),
                NSSize::new(PANEL_WIDTH - 36.0, 25.0),
            ));
            self.divider.setHidden(visible_count == 0);
            self.divider.setFrame(NSRect::new(
                NSPoint::new(0.0, height - HEADER_HEIGHT - DIVIDER_HEIGHT),
                NSSize::new(PANEL_WIDTH, DIVIDER_HEIGHT),
            ));
        }

        let selected = self.machine.selected_idx();

        // Cheap Arc clones for visible slice (at most 8 items).
        let visible_apps: Vec<(usize, Arc<AppEntry>)> = (0..visible_count)
            .filter_map(|i| {
                let abs = self.scroll_offset + i;
                self.machine
                    .results()
                    .get(abs)
                    .map(|r| (abs, Arc::clone(&r.app)))
            })
            .collect();

        let mut missing_icons: Vec<Arc<AppEntry>> = Vec::new();

        for i in 0..MAX_VISIBLE_ROWS {
            if let Some((abs_idx, app)) = visible_apps.get(i) {
                let is_selected = selected == Some(*abs_idx);
                let row_top = height
                    - HEADER_HEIGHT
                    - DIVIDER_HEIGHT
                    - LIST_PADDING
                    - (i as f64) * ROW_STRIDE;
                let row_y = row_top - ROW_HEIGHT;

                let needs_content = self.rows[i].displayed_id.as_deref() != Some(app.id.as_str());
                let cached_icon = self.icon_cache.get(&app.id).cloned();
                let needs_icon = needs_content || (!self.rows[i].displayed_has_icon && cached_icon.is_some());
                let needs_vis = !self.rows[i].displayed_visible;
                let needs_frame = (self.rows[i].displayed_y - row_y).abs() > 0.01;
                let needs_sel =
                    needs_vis || self.rows[i].displayed_selected != is_selected;

                if cached_icon.is_none() {
                    missing_icons.push(Arc::clone(app));
                }

                let palette = &self.palette;
                let row = &mut self.rows[i];

                if needs_vis {
                    row.container.setHidden(false);
                    row.displayed_visible = true;
                }

                if needs_frame {
                    row.container.setFrame(NSRect::new(
                        NSPoint::new(8.0, row_y),
                        NSSize::new(PANEL_WIDTH - 16.0, ROW_HEIGHT),
                    ));
                    row.displayed_y = row_y;
                }

                if needs_icon {
                    row.icon.setImage(cached_icon.as_deref());
                    row.displayed_has_icon = cached_icon.is_some();
                }

                if needs_content {
                    let title_str = NSString::from_str(&app.name);
                    row.title.setStringValue(&title_str);
                    let sub_str = NSString::from_str(&app.subtitle);
                    row.subtitle.setStringValue(&sub_str);
                    row.button.setTag(i as isize);
                    row.displayed_id = Some(app.id.clone());
                }

                if needs_sel {
                    row.accent_bar.setHidden(!is_selected);
                    if let Some(layer) = row.container.layer() {
                        if is_selected {
                            layer.setBackgroundColor(Some(&palette.sel_bg.CGColor()));
                            layer.setBorderWidth(0.5);
                            layer.setBorderColor(Some(&palette.sel_border.CGColor()));
                        } else {
                            layer.setBackgroundColor(Some(&palette.clear_bg.CGColor()));
                            layer.setBorderWidth(0.0);
                            layer.setBorderColor(None);
                        }
                    }
                    row.title.setTextColor(Some(if is_selected {
                        &palette.title_selected
                    } else {
                        &palette.title_normal
                    }));
                    row.subtitle.setTextColor(Some(if is_selected {
                        &palette.sub_selected
                    } else {
                        &palette.sub_normal
                    }));
                    row.displayed_selected = is_selected;
                }
            } else if self.rows[i].displayed_visible {
                let row = &mut self.rows[i];
                row.container.setHidden(true);
                row.displayed_visible = false;
                row.displayed_id = None;
                row.displayed_has_icon = false;
                row.displayed_selected = false;
            }
        }

        CATransaction::commit();

        // Schedule any uncached visible icons for the next runloop turn so first paint never stalls.
        if !missing_icons.is_empty() {
            DispatchQueue::main().exec_async(move || {
                let Some(mtm) = MainThreadMarker::new() else {
                    return;
                };
                CONTROLLER.with(|cell| {
                    if let Ok(mut borrow) = cell.try_borrow_mut() {
                        if let Some(ctrl) = borrow.as_mut() {
                            if ctrl.warm_icon_batch(&missing_icons) {
                                ctrl.render(mtm);
                            }
                        }
                    }
                });
            });
        }
    }
}

/// Progressively pre-warms all `.app` icons into RAM right after startup
/// (12 icons every 12ms) so every subsequent keystroke has zero disk I/O.
fn spawn_icon_prewarmer(apps: Vec<Arc<AppEntry>>) {
    std::thread::spawn(move || {
        // Yield briefly so the initial frame renders and visible icons load first.
        std::thread::sleep(Duration::from_millis(25));
        for chunk in apps.chunks(12) {
            let batch: Vec<Arc<AppEntry>> = chunk.to_vec();
            DispatchQueue::main().exec_async(move || {
                CONTROLLER.with(|cell| {
                    if let Ok(mut borrow) = cell.try_borrow_mut() {
                        if let Some(ctrl) = borrow.as_mut() {
                            let _ = ctrl.warm_icon_batch(&batch);
                        }
                    }
                });
            });
            std::thread::sleep(Duration::from_millis(12));
        }
    });
}

fn spawn_background_scanner(had_warm_cache: bool, initial_snapshot: Vec<AppEntry>) {
    std::thread::spawn(move || {
        let cache_path = default_catalog_cache_path();

        // Always perform a fresh scan in the background right after startup if we
        // booted from the warm cache (or had no cache yet) so startup never blocks on disk.
        let fresh = scan_applications();
        let changed = !had_warm_cache
            || fresh.len() != initial_snapshot.len()
            || fresh
                .iter()
                .zip(initial_snapshot.iter())
                .any(|(a, b)| a.id != b.id || a.name != b.name);

        if changed {
            if let Some(ref p) = cache_path {
                let _ = save_catalog_cache(p, &fresh);
            }
            let ver = SCAN_VERSION.fetch_add(1, Ordering::AcqRel) + 1;
            let prewarm: Vec<Arc<AppEntry>> = fresh.iter().cloned().map(Arc::new).collect();
            DispatchQueue::main().exec_async(move || {
                if let Some(mtm) = MainThreadMarker::new() {
                    dispatch_event(mtm, Event::ScanCompleted { ver, apps: fresh });
                }
            });
            spawn_icon_prewarmer(prewarm);
        } else if let Some(ref p) = cache_path {
            if !p.exists() {
                let _ = save_catalog_cache(p, &fresh);
            }
        }

        let dirs = default_app_dirs();
        let mut last_fp = dir_fingerprint(&dirs);
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let fp = dir_fingerprint(&dirs);
            if fp != last_fp {
                last_fp = fp;
                let ver = SCAN_VERSION.fetch_add(1, Ordering::AcqRel) + 1;
                let apps = scan_applications();
                if let Some(ref p) = cache_path {
                    let _ = save_catalog_cache(p, &apps);
                }
                DispatchQueue::main().exec_async(move || {
                    if let Some(mtm) = MainThreadMarker::new() {
                        dispatch_event(mtm, Event::ScanCompleted { ver, apps });
                    }
                });
            }
        }
    });
}

fn build_row(
    mtm: MainThreadMarker,
    idx: usize,
    delegate: &LauncherDelegate,
    palette: &ThemePalette,
    title_font: &NSFont,
    sub_font: &NSFont,
) -> RowWidgets {
    let row_w = PANEL_WIDTH - 16.0;
    let container = NSView::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(8.0, 0.0), NSSize::new(row_w, ROW_HEIGHT)),
    );
    container.setWantsLayer(true);
    if let Some(layer) = container.layer() {
        layer.setCornerRadius(7.0);
        layer.setMasksToBounds(true);
    }
    container.setHidden(true);

    let accent_bar = NSView::initWithFrame(
        mtm.alloc(),
        NSRect::new(
            NSPoint::new(4.0, (ROW_HEIGHT - 16.0) / 2.0),
            NSSize::new(2.5, 16.0),
        ),
    );
    accent_bar.setWantsLayer(true);
    if let Some(layer) = accent_bar.layer() {
        layer.setBackgroundColor(Some(&rgb(240, 185, 91, 0.92).CGColor()));
        layer.setCornerRadius(1.25);
    }
    accent_bar.setHidden(true);
    container.addSubview(&accent_bar);

    let icon_y = (ROW_HEIGHT - ICON_SIZE) / 2.0;
    let icon = NSImageView::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(14.0, icon_y), NSSize::new(ICON_SIZE, ICON_SIZE)),
    );
    icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    container.addSubview(&icon);

    let empty = NSString::from_str("");
    let title = NSTextField::labelWithString(&empty, mtm);
    title.setFrame(NSRect::new(
        NSPoint::new(44.0, 9.0),
        NSSize::new(row_w - 220.0, 19.0),
    ));
    title.setFont(Some(title_font));
    title.setTextColor(Some(&palette.title_normal));
    title.setMaximumNumberOfLines(1);
    container.addSubview(&title);

    let subtitle = NSTextField::labelWithString(&empty, mtm);
    subtitle.setFrame(NSRect::new(
        NSPoint::new(row_w - 170.0, 11.0),
        NSSize::new(158.0, 15.0),
    ));
    subtitle.setFont(Some(sub_font));
    subtitle.setTextColor(Some(&palette.sub_normal));
    subtitle.setAlignment(NSTextAlignment::Right);
    subtitle.setMaximumNumberOfLines(1);
    container.addSubview(&subtitle);

    let button = NSButton::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(row_w, ROW_HEIGHT)),
    );
    button.setTitle(&empty);
    button.setBordered(false);
    button.setTransparent(true);
    button.setTag(idx as isize);
    unsafe {
        button.setTarget(Some(delegate));
        button.setAction(Some(sel!(rowClicked:)));
    }
    container.addSubview(&button);

    RowWidgets {
        container,
        accent_bar,
        icon,
        title,
        subtitle,
        button,
        displayed_id: None,
        displayed_has_icon: false,
        displayed_selected: false,
        displayed_visible: false,
        displayed_y: -1.0,
    }
}

pub fn run(preset: HotkeyPreset, open_immediately: bool, log_timing: bool) -> Result<(), String> {
    let t0 = Instant::now();
    let mtm = MainThreadMarker::new().ok_or("command-space must run on the main thread")?;

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let t_app = t0.elapsed();

    let hotkey = register_global_hotkey(preset, on_hotkey_pressed)?;
    let t_hotkey = t0.elapsed();

    let frecency_path = default_frecency_path();
    let frecency = frecency_path
        .as_deref()
        .map(load_frecency)
        .unwrap_or_default();

    // Load warm catalog cache (~0.1ms) instead of walking /Applications on the main thread.
    let cache_path = default_catalog_cache_path();
    let (initial_apps, had_warm_cache) = match cache_path.as_deref().and_then(load_catalog_cache) {
        Some(cached) => (cached, true),
        None => (Vec::new(), false),
    };
    let app_count = initial_apps.len();
    let initial_snapshot = initial_apps.clone();
    let machine = LauncherMachine::new(initial_apps, 1, frecency);
    let prewarm_list: Vec<Arc<AppEntry>> = machine.catalog().to_vec();
    let t_catalog = t0.elapsed();

    let palette = ThemePalette::starlift();
    let delegate: Retained<LauncherDelegate> =
        unsafe { objc2::msg_send![mtm.alloc::<LauncherDelegate>(), init] };

    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let initial_rect = NSRect::new(
        NSPoint::new(400.0, 600.0),
        NSSize::new(PANEL_WIDTH, HEADER_HEIGHT),
    );
    let panel: Retained<LauncherPanel> = unsafe {
        objc2::msg_send![
            mtm.alloc::<LauncherPanel>(),
            initWithContentRect: initial_rect,
            styleMask: style,
            backing: NSBackingStoreType::Buffered,
            defer: false,
        ]
    };

    if let Some(dark) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
        panel.setAppearance(Some(&dark));
    }
    panel.setLevel(NSFloatingWindowLevel);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);
    panel.setMovableByWindowBackground(false);
    panel.setHidesOnDeactivate(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    panel.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

    let root_view = NSView::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(PANEL_WIDTH, HEADER_HEIGHT)),
    );
    root_view.setWantsLayer(true);
    if let Some(layer) = root_view.layer() {
        layer.setBackgroundColor(Some(&rgb(10, 11, 15, 0.985).CGColor()));
        layer.setCornerRadius(CORNER_RADIUS);
        layer.setMasksToBounds(true);
        layer.setBorderWidth(0.5);
        layer.setBorderColor(Some(&white(0.09).CGColor()));
    }

    let header_bg = NSView::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(PANEL_WIDTH, HEADER_HEIGHT)),
    );
    header_bg.setWantsLayer(true);
    if let Some(layer) = header_bg.layer() {
        layer.setBackgroundColor(Some(&rgb(5, 6, 9, 1.0).CGColor()));
    }
    root_view.addSubview(&header_bg);

    let top_sheen = NSView::initWithFrame(
        mtm.alloc(),
        NSRect::new(
            NSPoint::new(CORNER_RADIUS, HEADER_HEIGHT - 1.0),
            NSSize::new(PANEL_WIDTH - CORNER_RADIUS * 2.0, 0.5),
        ),
    );
    top_sheen.setWantsLayer(true);
    if let Some(layer) = top_sheen.layer() {
        layer.setBackgroundColor(Some(&white(0.065).CGColor()));
    }
    root_view.addSubview(&top_sheen);

    let search_field = NSTextField::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(18.0, 14.0), NSSize::new(PANEL_WIDTH - 36.0, 25.0)),
    );
    search_field.setBezeled(false);
    search_field.setBordered(false);
    search_field.setDrawsBackground(false);
    search_field.setFocusRingType(NSFocusRingType::None);
    search_field.setFont(Some(&NSFont::systemFontOfSize(17.0)));
    search_field.setTextColor(Some(&rgb(244, 244, 246, 1.0)));
    search_field.setPlaceholderString(Some(&NSString::from_str("Open…")));
    unsafe {
        search_field.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    }
    root_view.addSubview(&search_field);

    let divider = NSView::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(PANEL_WIDTH, DIVIDER_HEIGHT)),
    );
    divider.setWantsLayer(true);
    if let Some(layer) = divider.layer() {
        layer.setBackgroundColor(Some(&white(0.08).CGColor()));
    }
    divider.setHidden(true);
    root_view.addSubview(&divider);

    let title_font = NSFont::systemFontOfSize_weight(13.5, unsafe { NSFontWeightMedium });
    let sub_font =
        NSFont::monospacedSystemFontOfSize_weight(10.5, unsafe { NSFontWeightRegular });

    let mut rows = Vec::with_capacity(MAX_VISIBLE_ROWS);
    for i in 0..MAX_VISIBLE_ROWS {
        let row = build_row(mtm, i, &delegate, &palette, &title_font, &sub_font);
        root_view.addSubview(&row.container);
        rows.push(row);
    }

    panel.setContentView(Some(&root_view));

    CONTROLLER.with(|cell| {
        *cell.borrow_mut() = Some(Controller {
            machine,
            frecency_path,
            palette,
            panel,
            root_view,
            header_bg,
            top_sheen,
            search_field,
            divider,
            rows,
            _delegate: delegate,
            _hotkey: Some(hotkey),
            icon_cache: HashMap::with_capacity(app_count),
            active_show_epoch: 0,
            scroll_offset: 0,
            anchor_top_y: 700.0,
            anchor_x: 400.0,
            last_anchor_x: -1.0,
            last_anchor_top_y: -1.0,
            last_height: -1.0,
        });
    });

    let t_ui = t0.elapsed();

    if open_immediately {
        dispatch_event(mtm, Event::HotkeyPressed);
    }
    let t_show = t0.elapsed();

    // Defer non-critical startup work (Edit menu, icon prewarm, background scan)
    // until after the first frame is already on screen.
    install_edit_menu(mtm, &app);
    if !prewarm_list.is_empty() {
        spawn_icon_prewarmer(prewarm_list);
    }
    spawn_background_scanner(had_warm_cache, initial_snapshot);

    if log_timing {
        eprintln!(
            "startup timing: app={:.2}ms hotkey={:.2}ms catalog={:.2}ms ui={:.2}ms show={:.2}ms (cache={})",
            t_app.as_secs_f64() * 1000.0,
            t_hotkey.as_secs_f64() * 1000.0,
            t_catalog.as_secs_f64() * 1000.0,
            t_ui.as_secs_f64() * 1000.0,
            t_show.as_secs_f64() * 1000.0,
            had_warm_cache,
        );
    }

    eprintln!(
        "command-space ready — {} apps ({}) | hotkey: {}",
        app_count,
        if had_warm_cache { "warm cache" } else { "scanning..." },
        preset.label()
    );

    app.run();
    Ok(())
}

fn current_rss_mb() -> f64 {
    #[repr(C)]
    #[derive(Default)]
    struct Rusage {
        ru_utime: [i64; 2],
        ru_stime: [i64; 2],
        ru_maxrss: i64,
        _rest: [i64; 13],
    }
    unsafe extern "C" {
        fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    }
    let mut r = Rusage::default();
    if unsafe { getrusage(0, &mut r) } == 0 {
        r.ru_maxrss as f64 / (1024.0 * 1024.0)
    } else {
        0.0
    }
}

/// Deterministic end-to-end AppKit benchmark used by `autoresearch/eval.sh`.
pub fn run_bench() -> Result<(), String> {
    let t0 = Instant::now();
    let mtm = MainThreadMarker::new().ok_or("command-space must run on the main thread")?;

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let t_app = t0.elapsed();

    let frecency_path = default_frecency_path();
    let frecency = frecency_path
        .as_deref()
        .map(load_frecency)
        .unwrap_or_default();

    let cache_path = default_catalog_cache_path();
    let initial_apps = cache_path
        .as_deref()
        .and_then(load_catalog_cache)
        .unwrap_or_else(scan_applications);
    let app_count = initial_apps.len();
    let machine = LauncherMachine::new(initial_apps, 1, frecency);
    let all_apps: Vec<Arc<AppEntry>> = machine.catalog().to_vec();
    let t_catalog = t0.elapsed();

    let palette = ThemePalette::starlift();
    let delegate: Retained<LauncherDelegate> =
        unsafe { objc2::msg_send![mtm.alloc::<LauncherDelegate>(), init] };

    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let initial_rect = NSRect::new(
        NSPoint::new(400.0, 600.0),
        NSSize::new(PANEL_WIDTH, HEADER_HEIGHT),
    );
    let panel: Retained<LauncherPanel> = unsafe {
        objc2::msg_send![
            mtm.alloc::<LauncherPanel>(),
            initWithContentRect: initial_rect,
            styleMask: style,
            backing: NSBackingStoreType::Buffered,
            defer: false,
        ]
    };

    if let Some(dark) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
        panel.setAppearance(Some(&dark));
    }
    panel.setLevel(NSFloatingWindowLevel);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);
    panel.setMovableByWindowBackground(false);
    panel.setHidesOnDeactivate(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    panel.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

    let root_view = NSView::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(PANEL_WIDTH, HEADER_HEIGHT)),
    );
    root_view.setWantsLayer(true);
    if let Some(layer) = root_view.layer() {
        layer.setBackgroundColor(Some(&rgb(10, 11, 15, 0.985).CGColor()));
        layer.setCornerRadius(CORNER_RADIUS);
        layer.setMasksToBounds(true);
        layer.setBorderWidth(0.5);
        layer.setBorderColor(Some(&white(0.09).CGColor()));
    }

    let header_bg = NSView::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(PANEL_WIDTH, HEADER_HEIGHT)),
    );
    header_bg.setWantsLayer(true);
    if let Some(layer) = header_bg.layer() {
        layer.setBackgroundColor(Some(&rgb(5, 6, 9, 1.0).CGColor()));
    }
    root_view.addSubview(&header_bg);

    let top_sheen = NSView::initWithFrame(
        mtm.alloc(),
        NSRect::new(
            NSPoint::new(CORNER_RADIUS, HEADER_HEIGHT - 1.0),
            NSSize::new(PANEL_WIDTH - CORNER_RADIUS * 2.0, 0.5),
        ),
    );
    top_sheen.setWantsLayer(true);
    if let Some(layer) = top_sheen.layer() {
        layer.setBackgroundColor(Some(&white(0.065).CGColor()));
    }
    root_view.addSubview(&top_sheen);

    let search_field = NSTextField::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(18.0, 14.0), NSSize::new(PANEL_WIDTH - 36.0, 25.0)),
    );
    search_field.setBezeled(false);
    search_field.setBordered(false);
    search_field.setDrawsBackground(false);
    search_field.setFocusRingType(NSFocusRingType::None);
    search_field.setFont(Some(&NSFont::systemFontOfSize(17.0)));
    search_field.setTextColor(Some(&rgb(244, 244, 246, 1.0)));
    search_field.setPlaceholderString(Some(&NSString::from_str("Open…")));
    unsafe {
        search_field.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    }
    root_view.addSubview(&search_field);

    let divider = NSView::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(PANEL_WIDTH, DIVIDER_HEIGHT)),
    );
    divider.setWantsLayer(true);
    if let Some(layer) = divider.layer() {
        layer.setBackgroundColor(Some(&white(0.08).CGColor()));
    }
    divider.setHidden(true);
    root_view.addSubview(&divider);

    let title_font = NSFont::systemFontOfSize_weight(13.5, unsafe { NSFontWeightMedium });
    let sub_font =
        NSFont::monospacedSystemFontOfSize_weight(10.5, unsafe { NSFontWeightRegular });

    let mut rows = Vec::with_capacity(MAX_VISIBLE_ROWS);
    for i in 0..MAX_VISIBLE_ROWS {
        let row = build_row(mtm, i, &delegate, &palette, &title_font, &sub_font);
        root_view.addSubview(&row.container);
        rows.push(row);
    }

    panel.setContentView(Some(&root_view));

    CONTROLLER.with(|cell| {
        *cell.borrow_mut() = Some(Controller {
            machine,
            frecency_path,
            palette,
            panel,
            root_view,
            header_bg,
            top_sheen,
            search_field,
            divider,
            rows,
            _delegate: delegate,
            _hotkey: None,
            icon_cache: HashMap::with_capacity(app_count),
            active_show_epoch: 0,
            scroll_offset: 0,
            anchor_top_y: 700.0,
            anchor_x: 400.0,
            last_anchor_x: -1.0,
            last_anchor_top_y: -1.0,
            last_height: -1.0,
        });
    });

    let t_ui = t0.elapsed();

    // First cold show
    dispatch_event(mtm, Event::HotkeyPressed);
    let t_cold_show = t0.elapsed();

    // Pre-warm icons like steady-state resident daemon
    CONTROLLER.with(|cell| {
        if let Some(ctrl) = cell.borrow_mut().as_mut() {
            let _ = ctrl.warm_icon_batch(&all_apps);
        }
    });

    // Measure warm toggle off + warm toggle on (10 cycles)
    let mut warm_show_samples_us = Vec::with_capacity(10);
    for _ in 0..10 {
        dispatch_event(mtm, Event::Escape);
        let ts = Instant::now();
        dispatch_event(mtm, Event::HotkeyPressed);
        warm_show_samples_us.push(ts.elapsed().as_secs_f64() * 1_000_000.0);
    }
    warm_show_samples_us.sort_by(|a, b| a.total_cmp(b));
    let warm_show_ms = warm_show_samples_us[warm_show_samples_us.len() / 2] / 1000.0;

    // Measure real AppKit keystroke + render latency
    let queries = [
        "s", "sa", "saf", "safa", "", "v", "vs", "vsc", "", "t", "te", "ter", "term", "", "g",
        "gh", "gho", "zzz", "",
    ];
    let tk = Instant::now();
    let k_iters = 5;
    for _ in 0..k_iters {
        for q in queries {
            dispatch_event(mtm, Event::QueryChanged(q.to_string()));
        }
    }
    let keystroke_us = tk.elapsed().as_secs_f64() * 1_000_000.0 / (k_iters * queries.len()) as f64;

    // Measure real AppKit arrow navigation + render latency
    dispatch_event(mtm, Event::QueryChanged(String::new()));
    let ta = Instant::now();
    let a_iters = 80;
    for _ in 0..a_iters {
        dispatch_event(mtm, Event::MoveDown);
    }
    let arrow_us = ta.elapsed().as_secs_f64() * 1_000_000.0 / a_iters as f64;

    // Hide cleanly before exiting
    dispatch_event(mtm, Event::Escape);

    let rss_mb = current_rss_mb();

    println!(
        "BENCH app_ms={:.2} catalog_ms={:.2} ui_ms={:.2} startup_ms={:.2} warm_show_ms={:.3} keystroke_us={:.1} arrow_us={:.1} rss_mb={:.1} apps={}",
        t_app.as_secs_f64() * 1000.0,
        (t_catalog - t_app).as_secs_f64() * 1000.0,
        (t_ui - t_catalog).as_secs_f64() * 1000.0,
        t_cold_show.as_secs_f64() * 1000.0,
        warm_show_ms,
        keystroke_us,
        arrow_us,
        rss_mb,
        app_count,
    );
    Ok(())
}
