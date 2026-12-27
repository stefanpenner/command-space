pub mod hotkey;
pub mod sparkle;
pub mod spotlight;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{define_class, sel, AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSAlertStyle, NSAppearance,
    NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSApplication,
    NSApplicationActivationOptions, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSBackingStoreType, NSColor, NSControl, NSControlTextEditingDelegate, NSEvent,
    NSEventModifierFlags, NSEventType, NSFloatingWindowLevel, NSFocusRingType, NSFont,
    NSFontAttributeName, NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold,
    NSForegroundColorAttributeName, NSMenu, NSMenuItem, NSPanel, NSResponder,
    NSRunningApplication, NSScreen, NSTextField, NSTextFieldDelegate, NSTextView, NSView, NSWindow,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowDelegate, NSWindowStyleMask,
    NSWorkspace, NSWorkspaceOpenConfiguration,
};
use objc2_core_foundation::{CFType, CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGImage;
use objc2_foundation::{
    NSDate, NSMutableAttributedString, NSNotification, NSPoint, NSRange, NSRect, NSRunLoop, NSSize,
    NSString, NSURL,
};
use objc2_quartz_core::{
    kCAAlignmentRight, kCAGravityResizeAspect, kCATruncationEnd, CALayer, CATextLayer,
    CATransaction,
};

use crate::core::priority::{default_priority_path, load_priorities, save_priorities};
use crate::core::{
    utf16_match_ranges, AppEntry, Effect, Event, LaunchTarget, LauncherMachine, PanelVisibility,
};
use crate::macos::hotkey::{register_global_hotkey, HotkeyError, HotkeyHandle, HotkeyPreset};
use crate::rex;
use crate::scanner::{
    default_app_dirs, default_catalog_cache_path, dir_fingerprint, load_catalog_cache,
    save_catalog_cache, scan_applications, DirWatcher, WatchEvent,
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
const KEYCODE_DOWN_ARROW: u16 = 125;
const KEYCODE_UP_ARROW: u16 = 126;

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

fn cg_rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect::new(CGPoint::new(x, y), CGSize::new(w, h))
}

fn format_priority(priority: i32) -> String {
    if priority > 0 {
        format!("+{priority}")
    } else {
        priority.to_string()
    }
}

fn row_index_at_point(pt: NSPoint) -> Option<usize> {
    CONTROLLER.with(|cell| {
        let borrow = cell.try_borrow().ok()?;
        let ctrl = borrow.as_ref()?;
        let list_top = ctrl.last_height - HEADER_HEIGHT - DIVIDER_HEIGHT - LIST_PADDING;
        if pt.y > list_top || pt.y < LIST_PADDING {
            return None;
        }
        let row_idx = ((list_top - pt.y) / ROW_STRIDE).floor() as usize;
        let total_visible = ctrl.machine.results().len().min(MAX_VISIBLE_ROWS);
        if row_idx < total_visible {
            Some(ctrl.scroll_offset + row_idx)
        } else {
            None
        }
    })
}

fn show_row_context_menu(mtm: MainThreadMarker, event: &NSEvent, abs_idx: usize) {
    let info = CONTROLLER.with(|cell| {
        let borrow = cell.try_borrow().ok()?;
        let ctrl = borrow.as_ref()?;
        let results = ctrl.machine.results();
        let matched = results.get(abs_idx)?;
        if matches!(matched.app.target, LaunchTarget::RexRun { .. }) {
            return None;
        }
        let top_priority = results.first().map(|r| r.priority).unwrap_or(0);
        Some((
            matched.app.id.clone(),
            matched.app.name.clone(),
            matched.priority,
            top_priority,
            ctrl.root_view.clone(),
            ctrl._delegate.clone(),
            ctrl.active_show_epoch,
        ))
    });

    let Some((id, name, current_priority, top_priority, root_view, delegate, show_epoch)) = info
    else {
        return;
    };

    dispatch_event(mtm, Event::SelectRow(abs_idx));

    let menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("Priority"));
    menu.setAutoenablesItems(false);

    let header_title = format!("{name}  (Priority: {})", format_priority(current_priority));
    let header_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(&header_title),
            None,
            &NSString::from_str(""),
        )
    };
    header_item.setEnabled(false);
    menu.addItem(&header_item);
    menu.addItem(&NSMenuItem::separatorItem(mtm));

    let delegate_obj: &AnyObject = &delegate;
    let ns_id = NSString::from_str(&id);
    let ns_id_obj: &AnyObject = unsafe { &*(Retained::as_ptr(&ns_id) as *const AnyObject) };
    let add_priority_item =
        |title: &str, target_priority: i32, enabled: bool, key_equiv: &str, mods: NSEventModifierFlags| {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str(title),
                    Some(sel!(contextMenuSetPriority:)),
                    &NSString::from_str(key_equiv),
                )
            };
            if !key_equiv.is_empty() {
                item.setKeyEquivalentModifierMask(mods);
            }
            unsafe {
                item.setTarget(Some(delegate_obj));
                item.setRepresentedObject(Some(ns_id_obj));
            }
            item.setTag(target_priority as isize);
            item.setEnabled(enabled);
            menu.addItem(&item);
        };

    let make_first_prio = if top_priority < 0 {
        0
    } else {
        top_priority.saturating_add(1)
    };
    add_priority_item(
        "Make First",
        make_first_prio,
        abs_idx > 0,
        "",
        NSEventModifierFlags::empty(),
    );
    add_priority_item(
        "Increase Priority (+1)",
        current_priority.saturating_add(1),
        current_priority < i32::MAX,
        "\u{F700}",
        NSEventModifierFlags::Option,
    );
    add_priority_item(
        "Decrease Priority (-1)",
        current_priority.saturating_sub(1),
        current_priority > i32::MIN,
        "\u{F701}",
        NSEventModifierFlags::Option,
    );

    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add_priority_item(
        "Reset Priority",
        0,
        current_priority != 0,
        "",
        NSEventModifierFlags::empty(),
    );

    CONTEXT_MENU_OPEN.with(|flag| flag.set(true));

    NSMenu::popUpContextMenu_withEvent_forView(&menu, event, &root_view);

    CONTEXT_MENU_OPEN.with(|flag| flag.set(false));

    // Restore key focus to the launcher if the user stayed in our app; otherwise
    // dismiss cleanly if they clicked into another application while the menu was open.
    let app = NSApplication::sharedApplication(mtm);
    if app.isActive() {
        let handles = CONTROLLER.with(|cell| {
            let borrow = cell.try_borrow().ok()?;
            let ctrl = borrow.as_ref()?;
            if ctrl.machine.panel() == PanelVisibility::Visible {
                Some((ctrl.panel.clone(), ctrl.search_field.clone()))
            } else {
                None
            }
        });
        if let Some((panel, search_field)) = handles {
            panel.makeKeyAndOrderFront(None);
            if search_field.currentEditor().is_none() {
                let _ = panel.makeFirstResponder(Some(&search_field));
            }
        }
    } else {
        dispatch_event(mtm, Event::ResignKey { show_epoch });
    }
}

// ---------------------------------------------------------------------------
// Custom borderless NSPanel subclass that can become key window + hit-test rows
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

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let pt = event.locationInWindow();
            if let Some(abs_idx) = row_index_at_point(pt) {
                let mtm = MainThreadMarker::from(self);
                if event.modifierFlags().contains(NSEventModifierFlags::Control) {
                    show_row_context_menu(mtm, event, abs_idx);
                } else {
                    dispatch_event(mtm, Event::SelectAndConfirm(abs_idx));
                }
                return;
            }
            unsafe { objc2::msg_send![super(self), mouseDown: event] }
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            let pt = event.locationInWindow();
            if let Some(abs_idx) = row_index_at_point(pt) {
                let mtm = MainThreadMarker::from(self);
                show_row_context_menu(mtm, event, abs_idx);
                return;
            }
            unsafe { objc2::msg_send![super(self), rightMouseDown: event] }
        }

        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            if event.r#type() == NSEventType::KeyDown && !CONTEXT_MENU_OPEN.with(|f| f.get()) {
                let mods = event.modifierFlags()
                    & (NSEventModifierFlags::Command
                        | NSEventModifierFlags::Shift
                        | NSEventModifierFlags::Option
                        | NSEventModifierFlags::Control);
                if mods == NSEventModifierFlags::Option {
                    let delta = match event.keyCode() {
                        KEYCODE_UP_ARROW => Some(1),
                        KEYCODE_DOWN_ARROW => Some(-1),
                        _ => None,
                    };
                    if let Some(d) = delta {
                        let mtm = MainThreadMarker::from(self);
                        dispatch_event(mtm, Event::AdjustSelectedPriority(d));
                        return;
                    }
                }
            }
            unsafe { objc2::msg_send![super(self), sendEvent: event] }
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
                    if key == "u" && !shift {
                        let mtm = MainThreadMarker::from(self);
                        dispatch_event(mtm, Event::Escape);
                        sparkle::check_for_updates(mtm);
                        return objc2::runtime::Bool::YES;
                    }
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
// Combined window + text field delegate
// ---------------------------------------------------------------------------

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CommandSpaceDelegate"]
    struct LauncherDelegate;

    unsafe impl NSObjectProtocol for LauncherDelegate {}

    unsafe impl NSApplicationDelegate for LauncherDelegate {
        #[unsafe(method(applicationWillTerminate:))]
        fn application_will_terminate(&self, _notification: &NSNotification) {
            rex::shutdown_rex_stream();
        }
    }

    unsafe impl NSWindowDelegate for LauncherDelegate {
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _notification: &NSNotification) {
            if CONTEXT_MENU_OPEN.with(|flag| flag.get()) {
                return;
            }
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

    impl LauncherDelegate {
        #[unsafe(method(contextMenuSetPriority:))]
        fn context_menu_set_priority(&self, sender: &NSMenuItem) {
            let mtm = MainThreadMarker::from(self);
            let Some(rep) = sender.representedObject() else {
                return;
            };
            let Ok(ns_id) = rep.downcast::<NSString>() else {
                return;
            };
            let id = ns_id.to_string();
            let priority = sender.tag() as i32;
            dispatch_event(mtm, Event::SetPriority { id, priority });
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
);

struct RowLayers {
    container: Retained<CALayer>,
    icon: Retained<CALayer>,
    title: Retained<CATextLayer>,
    subtitle: Retained<CATextLayer>,
    displayed_key: Option<(String, String, String, u64, i32)>,
    displayed_has_icon: bool,
    displayed_selected: bool,
    displayed_visible: bool,
    displayed_y: f64,
}

struct Controller {
    machine: LauncherMachine,
    panel: Retained<LauncherPanel>,
    root_view: Retained<NSView>,
    header_bg: Retained<CALayer>,
    top_sheen: Retained<CALayer>,
    search_field: Retained<NSTextField>,
    divider: Retained<CALayer>,
    selection_pill: Retained<CALayer>,
    selection_pill_visible: bool,
    selection_pill_y: f64,
    rows: Vec<RowLayers>,
    title_base_font: Retained<NSFont>,
    title_match_font: Retained<NSFont>,
    title_dim_color: Retained<NSColor>,
    title_match_color: Retained<NSColor>,
    _delegate: Retained<LauncherDelegate>,
    _hotkey: Option<HotkeyHandle>,
    previous_app: Option<Retained<NSRunningApplication>>,
    icon_cache: HashMap<PathBuf, Retained<CGImage>>,
    label_cache: HashMap<(String, String, String), (Retained<NSString>, Retained<NSString>)>,
    attr_title_cache: HashMap<(String, Vec<u32>), Retained<NSMutableAttributedString>>,
    empty_str: Retained<NSString>,
    active_show_epoch: u64,
    scroll_offset: usize,
    anchor_top_y: f64,
    anchor_x: f64,
    last_anchor_x: f64,
    last_anchor_top_y: f64,
    last_height: f64,
}

thread_local! {
    static CONTROLLER: RefCell<Option<Controller>> = const { RefCell::new(None) };
    static PENDING_EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
    static DISPATCHING: Cell<bool> = const { Cell::new(false) };
    static CONTEXT_MENU_OPEN: Cell<bool> = const { Cell::new(false) };
}

static SCAN_VERSION: AtomicU64 = AtomicU64::new(1);
static REX_VERSION: AtomicU64 = AtomicU64::new(0);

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
            // Capture the previously frontmost app before activating ourselves so
            // dismissing can hand focus straight back without calling `app.hide(None)`.
            let prev = NSWorkspace::sharedWorkspace().frontmostApplication();
            let my_pid = std::process::id() as i32;
            let handles = CONTROLLER.with(|cell| {
                let mut borrow = cell.borrow_mut();
                let ctrl = borrow.as_mut()?;
                if let Some(p) = prev {
                    if p.processIdentifier() != my_pid {
                        ctrl.previous_app = Some(p);
                    }
                }
                ctrl.prepare_show(mtm, show_epoch);
                Some((
                    ctrl.panel.clone(),
                    ctrl.search_field.clone(),
                    ctrl.empty_str.clone(),
                ))
            });
            if let Some((panel, search_field, empty_str)) = handles {
                if !search_field.stringValue().is_empty() {
                    search_field.setStringValue(&empty_str);
                }
                panel.setIgnoresMouseEvents(false);
                panel.setAlphaValue(1.0);
                panel.makeKeyAndOrderFront(None);
                let app = NSApplication::sharedApplication(mtm);
                app.activate();
                if search_field.currentEditor().is_none() {
                    let _ = panel.makeFirstResponder(Some(&search_field));
                }
                // Safety fallback: if cooperative activation didn't grant key focus
                // (e.g., over a stubborn fullscreen app), force-activate on the next tick.
                let expected_epoch = show_epoch;
                DispatchQueue::main().exec_async(move || {
                    let Some(mtm) = MainThreadMarker::new() else {
                        return;
                    };
                    let needs_force = CONTROLLER.with(|cell| {
                        let Ok(borrow) = cell.try_borrow() else {
                            return None;
                        };
                        let ctrl = borrow.as_ref()?;
                        if ctrl.active_show_epoch == expected_epoch
                            && ctrl.machine.panel() == crate::core::PanelVisibility::Visible
                            && !ctrl.panel.isKeyWindow()
                        {
                            Some((ctrl.panel.clone(), ctrl.search_field.clone()))
                        } else {
                            None
                        }
                    });
                    if let Some((panel, search_field)) = needs_force {
                        let app = NSApplication::sharedApplication(mtm);
                        #[allow(deprecated)]
                        app.activateIgnoringOtherApps(true);
                        panel.makeKeyAndOrderFront(None);
                        if search_field.currentEditor().is_none() {
                            let _ = panel.makeFirstResponder(Some(&search_field));
                        }
                    }
                });
            }
        }
        Effect::HidePanel {
            restore_previous_app,
        } => {
            let (panel, search_field, empty_str, prev_app) = CONTROLLER.with(|cell| {
                let mut borrow = cell.borrow_mut();
                let Some(ctrl) = borrow.as_mut() else {
                    return (None, None, None, None);
                };
                let prev = if restore_previous_app {
                    ctrl.previous_app.take()
                } else {
                    ctrl.previous_app = None;
                    None
                };
                (
                    Some(ctrl.panel.clone()),
                    Some(ctrl.search_field.clone()),
                    Some(ctrl.empty_str.clone()),
                    prev,
                )
            });
            if let Some(panel) = panel {
                // Keep WindowServer backing surface warm at alpha=0 + mouse-passthrough
                // so the next Cmd+Space doesn't rebuild the window surface.
                panel.setAlphaValue(0.0);
                panel.setIgnoresMouseEvents(true);
                if let Some(prev) = prev_app {
                    let _ = prev.activateWithOptions(NSApplicationActivationOptions::empty());
                } else if restore_previous_app {
                    panel.orderOut(None);
                }
                if let (Some(sf), Some(empty)) = (search_field, empty_str) {
                    if !sf.stringValue().is_empty() {
                        sf.setStringValue(&empty);
                    }
                }
                CATransaction::flush();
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
        Effect::SavePriorities(priorities) => {
            if let Some(path) = default_priority_path() {
                enqueue_priority_save(path, priorities);
            }
        }
    }
}

/// Single-thread latest-wins coalescing saver for user priorities.
///
/// Prevents rapid `Cmd+Up`/`Cmd+Down` bursts from spawning unbounded OS threads
/// or racing out of order on disk.
fn enqueue_priority_save(path: PathBuf, priorities: HashMap<String, i32>) {
    static SAVER: OnceLock<Arc<(Mutex<Option<(PathBuf, HashMap<String, i32>)>>, Condvar)>> =
        OnceLock::new();

    let slot = SAVER.get_or_init(|| {
        let pair = Arc::new((
            Mutex::new(None::<(PathBuf, HashMap<String, i32>)>),
            Condvar::new(),
        ));
        let worker = Arc::clone(&pair);
        std::thread::spawn(move || {
            let (lock, cv) = &*worker;
            loop {
                let pending = {
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while guard.is_none() {
                        guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                    guard.take()
                };
                if let Some((p, map)) = pending {
                    let _ = save_priorities(&p, &map);
                }
            }
        });
        pair
    });

    let (lock, cv) = &**slot;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some((path, priorities));
    cv.notify_one();
}

fn open_application_async(ws: &NSWorkspace, path: &std::path::Path) {
    let path_str = NSString::from_str(&path.to_string_lossy());
    let url = NSURL::fileURLWithPath(&path_str);
    let config = NSWorkspaceOpenConfiguration::configuration();
    ws.openApplicationAtURL_configuration_completionHandler(&url, &config, None);
}

fn launch_app_direct(app: &AppEntry) {
    let ws = NSWorkspace::sharedWorkspace();
    match &app.target {
        LaunchTarget::AppBundle(path) => {
            open_application_async(&ws, path);
        }
        LaunchTarget::RexWindow {
            session_id,
            window_id,
            block_id,
            app_path,
        } => {
            open_application_async(&ws, app_path);
            let sid = session_id.clone();
            let wid = window_id.clone();
            let bid = block_id.clone();
            std::thread::spawn(move || {
                if let Some(rex_bin) = rex::find_rex_binary() {
                    rex::focus_rex_window(&rex_bin, &sid, &wid, bid.as_deref());
                }
            });
        }
        LaunchTarget::RexRun { command, app_path } => {
            open_application_async(&ws, app_path);
            let cmd = command.clone();
            std::thread::spawn(move || {
                if let Some(rex_bin) = rex::find_rex_binary() {
                    rex::open_pane_and_run(&rex_bin, &cmd);
                }
            });
        }
    }
}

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
        let px = ICON_SIZE * 2.0; // crisp @2x Retina (40x40 px)
        for app in apps {
            if self.icon_cache.contains_key(&app.path) {
                continue;
            }
            let cg = autoreleasepool(|_| {
                let path_str = NSString::from_str(&app.path.to_string_lossy());
                let raw = ws.iconForFile(&path_str);
                let mut proposed = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(px, px));
                unsafe { raw.CGImageForProposedRect_context_hints(&mut proposed, None, None) }
            });
            if let Some(cg_img) = cg {
                self.icon_cache.insert(app.path.clone(), cg_img);
                added_any = true;
            }
        }
        added_any
    }

    fn build_highlighted_title(
        &self,
        name: &str,
        matched_indices: &[u32],
    ) -> Retained<NSMutableAttributedString> {
        let ns_name = NSString::from_str(name);
        let attr = NSMutableAttributedString::initWithString(
            NSMutableAttributedString::alloc(),
            &ns_name,
        );
        let full_len = name.encode_utf16().count();
        let full_range = NSRange::new(0, full_len);
        unsafe {
            let base_font_obj: &AnyObject =
                &*(Retained::as_ptr(&self.title_base_font) as *const AnyObject);
            let dim_color_obj: &AnyObject =
                &*(Retained::as_ptr(&self.title_dim_color) as *const AnyObject);
            attr.addAttribute_value_range(NSFontAttributeName, base_font_obj, full_range);
            attr.addAttribute_value_range(
                NSForegroundColorAttributeName,
                dim_color_obj,
                full_range,
            );

            let match_font_obj: &AnyObject =
                &*(Retained::as_ptr(&self.title_match_font) as *const AnyObject);
            let match_color_obj: &AnyObject =
                &*(Retained::as_ptr(&self.title_match_color) as *const AnyObject);
            for (loc, len) in utf16_match_ranges(name, matched_indices) {
                let range = NSRange::new(loc, len);
                attr.addAttribute_value_range(NSFontAttributeName, match_font_obj, range);
                attr.addAttribute_value_range(
                    NSForegroundColorAttributeName,
                    match_color_obj,
                    range,
                );
            }
        }
        attr
    }

    fn render(&mut self, _mtm: MainThreadMarker) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);

        let total = self.machine.results().len();
        let visible_count = total.min(MAX_VISIBLE_ROWS);
        let prev_scroll = self.scroll_offset;

        if let Some(sel) = self.machine.selected_idx() {
            if sel < self.scroll_offset {
                self.scroll_offset = sel;
            } else if sel >= self.scroll_offset + MAX_VISIBLE_ROWS {
                self.scroll_offset = sel + 1 - MAX_VISIBLE_ROWS;
            }
            if total <= MAX_VISIBLE_ROWS {
                self.scroll_offset = 0;
            } else if self.scroll_offset + MAX_VISIBLE_ROWS > total {
                self.scroll_offset = total - MAX_VISIBLE_ROWS;
            }
        } else {
            self.scroll_offset = 0;
        }

        // Rotate existing row CALayers in place when scrolling by fewer than MAX_VISIBLE_ROWS
        // so surviving rows keep their rasterized CATextLayer/CGImage textures and only shift y.
        if self.scroll_offset != prev_scroll {
            let delta = self.scroll_offset as isize - prev_scroll as isize;
            if delta > 0 && (delta as usize) < MAX_VISIBLE_ROWS {
                self.rows.rotate_left(delta as usize);
            } else if delta < 0 && ((-delta) as usize) < MAX_VISIBLE_ROWS {
                self.rows.rotate_right((-delta) as usize);
            }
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
            self.header_bg
                .setFrame(cg_rect(0.0, height - HEADER_HEIGHT, PANEL_WIDTH, HEADER_HEIGHT));
            self.top_sheen.setFrame(cg_rect(
                CORNER_RADIUS,
                height - 1.0,
                PANEL_WIDTH - CORNER_RADIUS * 2.0,
                0.5,
            ));
            self.search_field.setFrame(NSRect::new(
                NSPoint::new(18.0, height - 39.0),
                NSSize::new(PANEL_WIDTH - 36.0, 25.0),
            ));
            self.divider.setHidden(visible_count == 0);
            self.divider.setFrame(cg_rect(
                0.0,
                height - HEADER_HEIGHT - DIVIDER_HEIGHT,
                PANEL_WIDTH,
                DIVIDER_HEIGHT,
            ));
        }

        let selected = self.machine.selected_idx();
        let query_gen = self.machine.query_gen();
        let mut selected_row_y: Option<f64> = None;
        let mut missing_icons: Vec<Arc<AppEntry>> = Vec::new();
        let row_w = PANEL_WIDTH - 16.0;

        for i in 0..MAX_VISIBLE_ROWS {
            let abs_idx = self.scroll_offset + i;
            if i < visible_count {
                let (app, priority) = {
                    let matched = &self.machine.results()[abs_idx];
                    (Arc::clone(&matched.app), matched.priority)
                };
                let is_selected = selected == Some(abs_idx);
                let row_top = height
                    - HEADER_HEIGHT
                    - DIVIDER_HEIGHT
                    - LIST_PADDING
                    - (i as f64) * ROW_STRIDE;
                let row_y = row_top - ROW_HEIGHT;

                if is_selected {
                    selected_row_y = Some(row_y);
                }

                let needs_content = match &self.rows[i].displayed_key {
                    Some((id, name, sub, qgen, prio)) => {
                        id != &app.id
                            || name != &app.name
                            || sub != &app.subtitle
                            || *qgen != query_gen
                            || *prio != priority
                    }
                    None => true,
                };
                let cached_icon = self.icon_cache.get(&app.path);
                let needs_icon =
                    needs_content || (!self.rows[i].displayed_has_icon && cached_icon.is_some());
                let needs_vis = !self.rows[i].displayed_visible;
                let needs_frame = (self.rows[i].displayed_y - row_y).abs() > 0.01;
                let needs_sel = needs_vis || self.rows[i].displayed_selected != is_selected;

                if cached_icon.is_none() {
                    missing_icons.push(Arc::clone(&app));
                }

                if needs_vis {
                    self.rows[i].container.setHidden(false);
                    self.rows[i].displayed_visible = true;
                }

                if needs_frame {
                    self.rows[i]
                        .container
                        .setFrame(cg_rect(8.0, row_y, row_w, ROW_HEIGHT));
                    self.rows[i].displayed_y = row_y;
                }

                if needs_icon {
                    let row = &mut self.rows[i];
                    unsafe {
                        let contents = cached_icon.map(|cg| {
                            let ptr: *const CGImage = &**cg;
                            &*(ptr as *const AnyObject)
                        });
                        row.icon.setContents(contents);
                    }
                    row.displayed_has_icon = cached_icon.is_some();
                }

                if needs_content {
                    let matched_indices = self.machine.match_indices_for(&app);
                    let display_subtitle = if priority > 0 {
                        format!("↑{priority} · {}", app.subtitle)
                    } else if priority < 0 {
                        format!("↓{} · {}", priority.unsigned_abs(), app.subtitle)
                    } else {
                        app.subtitle.clone()
                    };

                    let label_key = (app.id.clone(), app.name.clone(), display_subtitle);
                    if self.label_cache.len() >= 512 && !self.label_cache.contains_key(&label_key) {
                        self.label_cache.clear();
                    }
                    let (plain_title, sub_str) = self
                        .label_cache
                        .entry(label_key.clone())
                        .or_insert_with(|| {
                            (
                                NSString::from_str(&app.name),
                                NSString::from_str(&label_key.2),
                            )
                        });
                    let sub_ptr = Retained::as_ptr(sub_str);

                    if matched_indices.is_empty() {
                        let t_ptr = Retained::as_ptr(plain_title);
                        let row = &mut self.rows[i];
                        unsafe {
                            row.title.setString(Some(&*(t_ptr as *const AnyObject)));
                            row.subtitle.setString(Some(&*(sub_ptr as *const AnyObject)));
                        }
                    } else {
                        if self.attr_title_cache.len() > 512 {
                            self.attr_title_cache.clear();
                        }
                        let attr_key = (app.name.clone(), matched_indices.clone());
                        if !self.attr_title_cache.contains_key(&attr_key) {
                            let built = self.build_highlighted_title(&app.name, &matched_indices);
                            self.attr_title_cache.insert(attr_key.clone(), built);
                        }
                        let attr_ptr = Retained::as_ptr(&self.attr_title_cache[&attr_key]);
                        let row = &mut self.rows[i];
                        unsafe {
                            row.title.setString(Some(&*(attr_ptr as *const AnyObject)));
                            row.subtitle.setString(Some(&*(sub_ptr as *const AnyObject)));
                        }
                    }

                    self.rows[i].displayed_key = Some((
                        app.id.clone(),
                        app.name.clone(),
                        app.subtitle.clone(),
                        query_gen,
                        priority,
                    ));
                }

                let row = &mut self.rows[i];
                if needs_sel {
                    row.container.setOpacity(if is_selected { 1.0 } else { 0.74 });
                    row.displayed_selected = is_selected;
                }
            } else if self.rows[i].displayed_visible {
                let row = &mut self.rows[i];
                row.container.setHidden(true);
                row.displayed_visible = false;
                row.displayed_key = None;
                row.displayed_has_icon = false;
                row.displayed_selected = false;
            }
        }

        match selected_row_y {
            Some(y) => {
                if !self.selection_pill_visible {
                    self.selection_pill.setHidden(false);
                    self.selection_pill_visible = true;
                }
                if (self.selection_pill_y - y).abs() > 0.01 {
                    self.selection_pill.setFrame(cg_rect(8.0, y, row_w, ROW_HEIGHT));
                    self.selection_pill_y = y;
                }
            }
            None => {
                if self.selection_pill_visible {
                    self.selection_pill.setHidden(true);
                    self.selection_pill_visible = false;
                }
            }
        }

        CATransaction::commit();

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

fn spawn_icon_prewarmer(apps: Vec<Arc<AppEntry>>) {
    std::thread::spawn(move || {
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

        const FALLBACK_POLL_INTERVAL: Duration = Duration::from_secs(300);
        const COALESCE_DELAY: Duration = Duration::from_millis(250);

        let dirs = default_app_dirs();
        let mut last_fp = dir_fingerprint(&dirs);
        let mut watcher = DirWatcher::new(&dirs).ok();
        loop {
            match watcher.as_ref() {
                Some(w) => match w.wait(Some(FALLBACK_POLL_INTERVAL)) {
                    WatchEvent::Changed => std::thread::sleep(COALESCE_DELAY),
                    WatchEvent::Timeout => {}
                    WatchEvent::Error => {
                        watcher = None;
                        std::thread::sleep(FALLBACK_POLL_INTERVAL);
                    }
                },
                None => {
                    std::thread::sleep(FALLBACK_POLL_INTERVAL);
                    watcher = DirWatcher::new(&dirs).ok();
                }
            }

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
                // Re-arm watcher so newly created/recreated directories are observed.
                watcher = DirWatcher::new(&dirs).ok();
            }
        }
    });
}

fn spawn_rex_watcher() {
    let Some(rex_bin) = rex::find_rex_binary() else {
        return;
    };
    let rex_app = rex::find_rex_app();
    let trigger = Arc::new(rex::CoalescingTrigger::new());

    // Worker thread: owns all `fetch_rex_tabs()` subprocess calls, coalescing bursts
    // via a 1-bit dirty mailbox and enforcing a minimum cooldown between refreshes.
    let worker_bin = rex_bin.clone();
    let worker_trigger = Arc::clone(&trigger);
    std::thread::spawn(move || {
        const SETTLE_WINDOW: Duration = Duration::from_millis(150);
        const MIN_REFRESH_INTERVAL: Duration = Duration::from_millis(250);

        let mut last_sig: Vec<(String, String, String)> = Vec::new();
        let mut last_refresh = Instant::now() - Duration::from_secs(10);

        let mut publish_if_changed = || {
            let since_last = last_refresh.elapsed();
            if since_last < MIN_REFRESH_INTERVAL {
                std::thread::sleep(MIN_REFRESH_INTERVAL - since_last);
            }
            last_refresh = Instant::now();
            let tabs = rex::fetch_rex_tabs(&worker_bin, &rex_app);
            let sig: Vec<(String, String, String)> = tabs
                .iter()
                .map(|t| (t.id.clone(), t.name.clone(), t.subtitle.clone()))
                .collect();
            if sig != last_sig {
                last_sig = sig;
                let ver = REX_VERSION.fetch_add(1, Ordering::AcqRel) + 1;
                DispatchQueue::main().exec_async(move || {
                    if let Some(mtm) = MainThreadMarker::new() {
                        dispatch_event(mtm, Event::RexTabsUpdated { ver, tabs });
                    }
                });
            }
        };

        publish_if_changed();
        while worker_trigger.wait_dirty() {
            worker_trigger.settle_and_clear(SETTLE_WINDOW);
            if rex::is_shutdown_requested() {
                break;
            }
            publish_if_changed();
        }
    });

    // Reader thread: drains `rex events --json` continuously without ever running I/O
    // or subprocesses, backing off exponentially when Rex server is stopped.
    std::thread::spawn(move || {
        let mut backoff = rex::RexBackoff::new();
        loop {
            let exit = rex::stream_rex_events(&rex_bin, &trigger);
            let Some(decision) = backoff.on_exit(exit) else {
                trigger.close();
                break;
            };
            std::thread::sleep(decision.delay);
            if rex::is_shutdown_requested() {
                trigger.close();
                break;
            }
            if decision.mark_dirty {
                trigger.mark_dirty();
            }
        }
    });
}

fn build_row_layers(
    scale: f64,
    title_font: &NSFont,
    sub_font: &NSFont,
    title_color: &NSColor,
    sub_color: &NSColor,
) -> RowLayers {
    let row_w = PANEL_WIDTH - 16.0;
    let container = CALayer::layer();
    container.setFrame(cg_rect(8.0, 0.0, row_w, ROW_HEIGHT));
    container.setHidden(true);

    let icon_y = (ROW_HEIGHT - ICON_SIZE) / 2.0;
    let icon = CALayer::layer();
    icon.setFrame(cg_rect(14.0, icon_y, ICON_SIZE, ICON_SIZE));
    icon.setContentsScale(scale);
    icon.setContentsGravity(unsafe { kCAGravityResizeAspect });
    container.addSublayer(&icon);

    let title = CATextLayer::layer();
    title.setFrame(cg_rect(44.0, 10.0, row_w - 220.0, 18.0));
    title.setContentsScale(scale);
    title.setFontSize(13.5);
    title.setForegroundColor(Some(&title_color.CGColor()));
    title.setTruncationMode(unsafe { kCATruncationEnd });
    unsafe {
        let f_ptr: *const NSFont = title_font;
        title.setFont(Some(&*(f_ptr as *const CFType)));
    }
    container.addSublayer(&title);

    let subtitle = CATextLayer::layer();
    subtitle.setFrame(cg_rect(row_w - 170.0, 12.0, 158.0, 14.0));
    subtitle.setContentsScale(scale);
    subtitle.setFontSize(10.5);
    subtitle.setForegroundColor(Some(&sub_color.CGColor()));
    subtitle.setAlignmentMode(unsafe { kCAAlignmentRight });
    subtitle.setTruncationMode(unsafe { kCATruncationEnd });
    unsafe {
        let f_ptr: *const NSFont = sub_font;
        subtitle.setFont(Some(&*(f_ptr as *const CFType)));
    }
    container.addSublayer(&subtitle);

    RowLayers {
        container,
        icon,
        title,
        subtitle,
        displayed_key: None,
        displayed_has_icon: false,
        displayed_selected: false,
        displayed_visible: false,
        displayed_y: -1.0,
    }
}

fn build_controller(
    mtm: MainThreadMarker,
    machine: LauncherMachine,
    hotkey: Option<HotkeyHandle>,
    app_count: usize,
) -> Controller {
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
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);
    panel.setMovableByWindowBackground(false);
    panel.setHidesOnDeactivate(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::Transient
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    panel.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

    let scale = NSScreen::mainScreen(mtm)
        .map(|s| s.backingScaleFactor())
        .unwrap_or(2.0);

    let root_view = NSView::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(PANEL_WIDTH, HEADER_HEIGHT)),
    );
    root_view.setWantsLayer(true);
    let root_layer = root_view.layer().expect("layer-backed root_view");
    root_layer.setBackgroundColor(Some(&rgb(10, 11, 15, 0.985).CGColor()));
    root_layer.setCornerRadius(CORNER_RADIUS);
    root_layer.setMasksToBounds(true);
    root_layer.setBorderWidth(0.5);
    root_layer.setBorderColor(Some(&white(0.09).CGColor()));

    let header_bg = CALayer::layer();
    header_bg.setFrame(cg_rect(0.0, 0.0, PANEL_WIDTH, HEADER_HEIGHT));
    header_bg.setBackgroundColor(Some(&rgb(5, 6, 9, 1.0).CGColor()));
    root_layer.addSublayer(&header_bg);

    let top_sheen = CALayer::layer();
    top_sheen.setFrame(cg_rect(
        CORNER_RADIUS,
        HEADER_HEIGHT - 1.0,
        PANEL_WIDTH - CORNER_RADIUS * 2.0,
        0.5,
    ));
    top_sheen.setBackgroundColor(Some(&white(0.065).CGColor()));
    root_layer.addSublayer(&top_sheen);

    let divider = CALayer::layer();
    divider.setFrame(cg_rect(0.0, 0.0, PANEL_WIDTH, DIVIDER_HEIGHT));
    divider.setBackgroundColor(Some(&white(0.08).CGColor()));
    divider.setHidden(true);
    root_layer.addSublayer(&divider);

    let row_w = PANEL_WIDTH - 16.0;
    let selection_pill = CALayer::layer();
    selection_pill.setFrame(cg_rect(8.0, 0.0, row_w, ROW_HEIGHT));
    selection_pill.setBackgroundColor(Some(&white(0.055).CGColor()));
    selection_pill.setCornerRadius(7.0);
    selection_pill.setMasksToBounds(true);
    selection_pill.setBorderWidth(0.5);
    selection_pill.setBorderColor(Some(&white(0.08).CGColor()));
    let accent_bar = CALayer::layer();
    accent_bar.setFrame(cg_rect(4.0, (ROW_HEIGHT - 16.0) / 2.0, 2.5, 16.0));
    accent_bar.setBackgroundColor(Some(&rgb(240, 185, 91, 0.92).CGColor()));
    accent_bar.setCornerRadius(1.25);
    selection_pill.addSublayer(&accent_bar);
    selection_pill.setHidden(true);
    root_layer.addSublayer(&selection_pill);

    let fg = rgb(244, 244, 246, 1.0);
    let sub_color = rgb(161, 164, 178, 0.9);
    let title_font = NSFont::systemFontOfSize_weight(13.5, unsafe { NSFontWeightMedium });
    let title_base_font = NSFont::systemFontOfSize_weight(13.5, unsafe { NSFontWeightRegular });
    let title_match_font = NSFont::systemFontOfSize_weight(13.5, unsafe { NSFontWeightSemibold });
    let title_dim_color = rgb(194, 198, 212, 1.0);
    let title_match_color = rgb(246, 198, 104, 1.0);
    let sub_font =
        NSFont::monospacedSystemFontOfSize_weight(10.5, unsafe { NSFontWeightRegular });

    let mut rows = Vec::with_capacity(MAX_VISIBLE_ROWS);
    for _ in 0..MAX_VISIBLE_ROWS {
        let row = build_row_layers(scale, &title_font, &sub_font, &fg, &sub_color);
        root_layer.addSublayer(&row.container);
        rows.push(row);
    }

    let search_field = NSTextField::initWithFrame(
        mtm.alloc(),
        NSRect::new(NSPoint::new(18.0, 14.0), NSSize::new(PANEL_WIDTH - 36.0, 25.0)),
    );
    search_field.setBezeled(false);
    search_field.setBordered(false);
    search_field.setDrawsBackground(false);
    search_field.setFocusRingType(NSFocusRingType::None);
    search_field.setFont(Some(&NSFont::systemFontOfSize(17.0)));
    search_field.setTextColor(Some(&fg));
    search_field.setPlaceholderString(Some(&NSString::from_str("Open…")));
    unsafe {
        search_field.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    }
    root_view.addSubview(&search_field);

    panel.setContentView(Some(&root_view));

    Controller {
        machine,
        panel,
        root_view,
        header_bg,
        top_sheen,
        search_field,
        divider,
        selection_pill,
        selection_pill_visible: false,
        selection_pill_y: -1.0,
        rows,
        title_base_font,
        title_match_font,
        title_dim_color,
        title_match_color,
        _delegate: delegate,
        _hotkey: hotkey,
        previous_app: None,
        icon_cache: HashMap::with_capacity(app_count),
        label_cache: HashMap::with_capacity(app_count),
        attr_title_cache: HashMap::with_capacity(64),
        empty_str: NSString::from_str(""),
        active_show_epoch: 0,
        scroll_offset: 0,
        anchor_top_y: 700.0,
        anchor_x: 400.0,
        last_anchor_x: -1.0,
        last_anchor_top_y: -1.0,
        last_height: -1.0,
    }
}

fn show_hotkey_alert(
    mtm: MainThreadMarker,
    app: &NSApplication,
    title: &str,
    body: &str,
    buttons: [&str; 3],
) -> isize {
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);

    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(body));
    for label in buttons {
        alert.addButtonWithTitle(&NSString::from_str(label));
    }
    alert.runModal()
}

fn retry_register_hotkey(preset: HotkeyPreset, attempts: usize, delay: Duration) -> Result<HotkeyHandle, HotkeyError> {
    let mut last_err = HotkeyError::AlreadyClaimed(preset);
    for attempt in 0..attempts {
        match register_global_hotkey(preset, on_hotkey_pressed) {
            Ok(handle) => return Ok(handle),
            Err(HotkeyError::Other(msg)) => return Err(HotkeyError::Other(msg)),
            Err(err @ HotkeyError::AlreadyClaimed(_)) => {
                last_err = err;
                if attempt + 1 < attempts {
                    std::thread::sleep(delay);
                }
            }
        }
    }
    Err(last_err)
}

fn acquire_global_hotkey(
    mtm: MainThreadMarker,
    app: &NSApplication,
    preset: HotkeyPreset,
) -> Result<HotkeyHandle, String> {
    match register_global_hotkey(preset, on_hotkey_pressed) {
        Ok(handle) => return Ok(handle),
        Err(HotkeyError::Other(msg)) => return Err(msg),
        Err(HotkeyError::AlreadyClaimed(_)) => {}
    }

    let mut auto_disable_attempted = false;
    let mut auto_disable_error: Option<String> = None;
    let mut opened_settings = false;

    loop {
        let can_auto_disable = preset == HotkeyPreset::CmdSpace
            && !auto_disable_attempted
            && !opened_settings
            && spotlight::is_spotlight_cmd_space_enabled();

        if can_auto_disable {
            let response = show_hotkey_alert(
                mtm,
                app,
                "Cmd+Space is used by Spotlight",
                "CommandSpace needs Cmd+Space to open. Disable the Spotlight shortcut to use it.",
                [
                    "Disable Spotlight Shortcut",
                    "Open Keyboard Settings",
                    "Quit",
                ],
            );

            if response == NSAlertFirstButtonReturn {
                auto_disable_attempted = true;
                match spotlight::disable_spotlight_cmd_space() {
                    Ok(()) => {
                        match retry_register_hotkey(preset, 15, Duration::from_millis(100)) {
                            Ok(handle) => return Ok(handle),
                            Err(HotkeyError::Other(msg)) => return Err(msg),
                            Err(HotkeyError::AlreadyClaimed(_)) => {
                                auto_disable_error = None;
                            }
                        }
                    }
                    Err(err) => {
                        eprintln!("warning: could not disable Spotlight shortcut automatically: {err}");
                        auto_disable_error = Some(err);
                    }
                }
                continue;
            } else if response == NSAlertSecondButtonReturn {
                spotlight::open_keyboard_settings();
                opened_settings = true;
                continue;
            } else {
                return Err(HotkeyError::AlreadyClaimed(preset).to_string());
            }
        }

        let (title, body) = if opened_settings {
            (
                format!("Disable {} in Keyboard Settings", preset.label()),
                "Open Keyboard Shortcuts → Spotlight, then uncheck Show Spotlight search. Click Try Again when done.".to_string(),
            )
        } else if auto_disable_attempted {
            let detail = match &auto_disable_error {
                Some(_) => "macOS blocked the automatic change. Open Keyboard Settings → Keyboard Shortcuts → Spotlight, uncheck Show Spotlight search, then click Try Again.",
                None => "macOS has not released Cmd+Space yet. Open Keyboard Settings → Keyboard Shortcuts → Spotlight, confirm Show Spotlight search is unchecked, then click Try Again.",
            };
            ("Cmd+Space is still in use".to_string(), detail.to_string())
        } else {
            (
                format!("{} is already in use", preset.label()),
                format!(
                    "Another app (or another copy of CommandSpace) is using {}. Disable its shortcut or quit it, then click Try Again.",
                    preset.label()
                ),
            )
        };

        let response = show_hotkey_alert(
            mtm,
            app,
            &title,
            &body,
            ["Try Again", "Open Keyboard Settings", "Quit"],
        );

        if response == NSAlertFirstButtonReturn {
            match register_global_hotkey(preset, on_hotkey_pressed) {
                Ok(handle) => return Ok(handle),
                Err(HotkeyError::Other(msg)) => return Err(msg),
                Err(HotkeyError::AlreadyClaimed(_)) => continue,
            }
        } else if response == NSAlertSecondButtonReturn {
            spotlight::open_keyboard_settings();
            opened_settings = true;
            continue;
        } else {
            return Err(HotkeyError::AlreadyClaimed(preset).to_string());
        }
    }
}

pub fn run(preset: HotkeyPreset, open_immediately: bool, log_timing: bool) -> Result<(), String> {
    let t0 = Instant::now();
    let mtm = MainThreadMarker::new().ok_or("command-space must run on the main thread")?;

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let t_app = t0.elapsed();

    let hotkey = acquire_global_hotkey(mtm, &app, preset)?;
    let t_hotkey = t0.elapsed();

    let cache_path = default_catalog_cache_path();
    let (initial_apps, had_warm_cache) = match cache_path.as_deref().and_then(load_catalog_cache) {
        Some(cached) => (cached, true),
        None => (Vec::new(), false),
    };
    let app_count = initial_apps.len();
    let initial_snapshot = initial_apps.clone();
    let initial_priorities = default_priority_path()
        .as_deref()
        .map(load_priorities)
        .unwrap_or_default();
    let machine = LauncherMachine::with_priorities(initial_apps, 1, initial_priorities);
    let prewarm_list: Vec<Arc<AppEntry>> = machine.catalog().to_vec();
    let t_catalog = t0.elapsed();

    let controller = build_controller(mtm, machine, Some(hotkey), app_count);
    app.setDelegate(Some(ProtocolObject::from_ref(&*controller._delegate)));
    CONTROLLER.with(|cell| {
        *cell.borrow_mut() = Some(controller);
    });
    let t_ui = t0.elapsed();

    if open_immediately {
        dispatch_event(mtm, Event::HotkeyPressed);
    }
    let t_show = t0.elapsed();

    install_edit_menu(mtm, &app);
    if !prewarm_list.is_empty() {
        spawn_icon_prewarmer(prewarm_list);
    }
    spawn_background_scanner(had_warm_cache, initial_snapshot);
    spawn_rex_watcher();
    // Start Sparkle 2 asynchronously after launch so startup latency stays untouched.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(3));
        DispatchQueue::main().exec_async(|| {
            if let Some(mtm) = MainThreadMarker::new() {
                sparkle::init_if_bundled(mtm);
            }
        });
    });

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
        if had_warm_cache {
            "warm cache"
        } else {
            "scanning..."
        },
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

pub fn run_bench() -> Result<(), String> {
    let t0 = Instant::now();
    let mtm = MainThreadMarker::new().ok_or("command-space must run on the main thread")?;

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let t_app = t0.elapsed();

    let cache_path = default_catalog_cache_path();
    let initial_apps = cache_path
        .as_deref()
        .and_then(load_catalog_cache)
        .unwrap_or_else(scan_applications);
    let app_count = initial_apps.len();
    let machine = LauncherMachine::new(initial_apps, 1);
    let all_apps: Vec<Arc<AppEntry>> = machine.catalog().to_vec();
    let t_catalog = t0.elapsed();

    let controller = build_controller(mtm, machine, None, app_count);
    CONTROLLER.with(|cell| {
        *cell.borrow_mut() = Some(controller);
    });
    let t_ui = t0.elapsed();

    dispatch_event(mtm, Event::HotkeyPressed);
    CATransaction::flush();
    let t_cold_show = t0.elapsed();
    // Emit immediately after first flushed frame so external callers can measure true exec -> frame.
    let now_epoch_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    println!("COLD_READY epoch_ms={now_epoch_ms:.3} in_proc_ms={:.2}", t_cold_show.as_secs_f64() * 1000.0);

    CONTROLLER.with(|cell| {
        if let Some(ctrl) = cell.borrow_mut().as_mut() {
            let _ = ctrl.warm_icon_batch(&all_apps);
        }
    });

    let runloop = NSRunLoop::mainRunLoop();
    let drain_ms = |ms: f64| {
        let until = NSDate::dateWithTimeIntervalSinceNow(ms / 1000.0);
        runloop.runUntilDate(&until);
    };

    // Measure honest warm opens: hide, drain runloop so WindowServer/prev app settle,
    // then time HotkeyPressed + CATransaction::flush() and check whether key focus landed.
    let mut warm_show_samples_us = Vec::with_capacity(5);
    let mut was_inactive_count = 0usize;
    let mut needed_fallback_count = 0usize;
    for _ in 0..5 {
        dispatch_event(mtm, Event::Escape);
        CATransaction::flush();
        drain_ms(80.0);

        if !app.isActive() {
            was_inactive_count += 1;
        }

        let ts = Instant::now();
        dispatch_event(mtm, Event::HotkeyPressed);
        CATransaction::flush();
        let immediate_us = ts.elapsed().as_secs_f64() * 1_000_000.0;

        let is_key_now = CONTROLLER.with(|c| {
            c.borrow().as_ref().map(|ctrl| ctrl.panel.isKeyWindow()).unwrap_or(false)
        });
        if !is_key_now {
            needed_fallback_count += 1;
            drain_ms(20.0);
        }
        warm_show_samples_us.push(immediate_us);
    }
    warm_show_samples_us.sort_by(|a, b| a.total_cmp(b));
    let warm_show_ms = warm_show_samples_us[warm_show_samples_us.len() / 2] / 1000.0;

    // Measure keystroke + render WITH CATransaction::flush()
    let queries = [
        "s", "sa", "saf", "safa", "", "v", "vs", "vsc", "", "t", "te", "ter", "term", "", "g",
        "gh", "gho", "zzz", "",
    ];
    let tk = Instant::now();
    let k_iters = 5;
    for _ in 0..k_iters {
        for q in queries {
            dispatch_event(mtm, Event::QueryChanged(q.to_string()));
            CATransaction::flush();
        }
    }
    let keystroke_us = tk.elapsed().as_secs_f64() * 1_000_000.0 / (k_iters * queries.len()) as f64;

    // Measure arrow navigation + render WITH CATransaction::flush()
    dispatch_event(mtm, Event::QueryChanged(String::new()));
    CATransaction::flush();
    let ta = Instant::now();
    let a_iters = 80;
    for _ in 0..a_iters {
        dispatch_event(mtm, Event::MoveDown);
        CATransaction::flush();
    }
    let arrow_us = ta.elapsed().as_secs_f64() * 1_000_000.0 / a_iters as f64;

    dispatch_event(mtm, Event::Escape);
    CATransaction::flush();
    let rss_mb = current_rss_mb();

    println!(
        "BENCH app_ms={:.2} catalog_ms={:.2} ui_ms={:.2} startup_ms={:.2} warm_show_ms={:.3} keystroke_us={:.1} arrow_us={:.1} rss_mb={:.1} apps={} inactive_before={} fallback_needed={}",
        t_app.as_secs_f64() * 1000.0,
        (t_catalog - t_app).as_secs_f64() * 1000.0,
        (t_ui - t_catalog).as_secs_f64() * 1000.0,
        t_cold_show.as_secs_f64() * 1000.0,
        warm_show_ms,
        keystroke_us,
        arrow_us,
        rss_mb,
        app_count,
        was_inactive_count,
        needed_fallback_count,
    );
    Ok(())
}
