use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

type OSStatus = i32;
type OSType = u32;
type OptionBits = u32;
type ItemCount = usize;

type EventTargetRef = *mut c_void;
type EventHandlerCallRef = *mut c_void;
type EventRef = *mut c_void;
type EventHandlerRef = *mut c_void;
type EventHotKeyRef = *mut c_void;

type EventHandlerProcPtr = unsafe extern "C" fn(
    in_handler_call_ref: EventHandlerCallRef,
    in_event: EventRef,
    in_user_data: *mut c_void,
) -> OSStatus;

#[repr(C)]
#[derive(Clone, Copy)]
struct EventTypeSpec {
    event_class: OSType,
    event_kind: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyID {
    signature: OSType,
    id: u32,
}

const K_EVENT_CLASS_KEYBOARD: OSType = u32::from_be_bytes(*b"keyb");
const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
const K_EVENT_HOT_KEY_EXCLUSIVE: OptionBits = 1 << 0;
const EVENT_HOT_KEY_EXISTS_ERR: OSStatus = -9878;

const K_VK_SPACE: u32 = 49;
const CMD_KEY: u32 = 1 << 8;
const OPTION_KEY: u32 = 1 << 11;
const CONTROL_KEY: u32 = 1 << 12;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> EventTargetRef;
    fn InstallEventHandler(
        in_target: EventTargetRef,
        in_handler: EventHandlerProcPtr,
        in_num_types: ItemCount,
        in_list: *const EventTypeSpec,
        in_user_data: *mut c_void,
        out_ref: *mut EventHandlerRef,
    ) -> OSStatus;
    fn RegisterEventHotKey(
        in_hot_key_code: u32,
        in_hot_key_modifiers: u32,
        in_hot_key_id: EventHotKeyID,
        in_target: EventTargetRef,
        in_options: OptionBits,
        out_ref: *mut EventHotKeyRef,
    ) -> OSStatus;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyPreset {
    CmdSpace,
    OptSpace,
    CtrlSpace,
}

impl HotkeyPreset {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cmd+space" | "command+space" | "cmd" => Ok(Self::CmdSpace),
            "opt+space" | "option+space" | "alt+space" | "opt" => Ok(Self::OptSpace),
            "ctrl+space" | "control+space" | "ctrl" => Ok(Self::CtrlSpace),
            other => Err(format!(
                "unsupported hotkey '{other}'; expected cmd+space, opt+space, or ctrl+space"
            )),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CmdSpace => "Cmd+Space",
            Self::OptSpace => "Option+Space",
            Self::CtrlSpace => "Ctrl+Space",
        }
    }

    fn carbon_modifiers(self) -> u32 {
        match self {
            Self::CmdSpace => CMD_KEY,
            Self::OptSpace => OPTION_KEY,
            Self::CtrlSpace => CONTROL_KEY,
        }
    }
}

static CALLBACK: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

unsafe extern "C" fn carbon_hotkey_handler(
    _call_ref: EventHandlerCallRef,
    _event: EventRef,
    _user_data: *mut c_void,
) -> OSStatus {
    let ptr = CALLBACK.load(Ordering::Acquire);
    if !ptr.is_null() {
        let cb: fn() = unsafe { std::mem::transmute(ptr) };
        cb();
    }
    0
}

pub struct HotkeyHandle {
    _handler: EventHandlerRef,
    _hotkey: EventHotKeyRef,
}

/// Registers a system-wide macOS hotkey via Carbon `RegisterEventHotKey`.
/// Requires no Accessibility permissions.
pub fn register_global_hotkey(preset: HotkeyPreset, callback: fn()) -> Result<HotkeyHandle, String> {
    CALLBACK.store(callback as *mut c_void, Ordering::Release);

    let event_spec = EventTypeSpec {
        event_class: K_EVENT_CLASS_KEYBOARD,
        event_kind: K_EVENT_HOT_KEY_PRESSED,
    };

    let mut handler_ref: EventHandlerRef = std::ptr::null_mut();
    let mut hotkey_ref: EventHotKeyRef = std::ptr::null_mut();

    unsafe {
        let target = GetApplicationEventTarget();
        let status = InstallEventHandler(
            target,
            carbon_hotkey_handler,
            1,
            &event_spec,
            std::ptr::null_mut(),
            &mut handler_ref,
        );
        if status != 0 {
            return Err(format!("InstallEventHandler failed with OSStatus {status}"));
        }

        let hotkey_id = EventHotKeyID {
            signature: u32::from_be_bytes(*b"CMDS"),
            id: 1,
        };

        // Try exclusive first so we can warn clearly if Spotlight or another app holds it,
        // then fall back to non-exclusive registration if needed.
        let status = RegisterEventHotKey(
            K_VK_SPACE,
            preset.carbon_modifiers(),
            hotkey_id,
            target,
            K_EVENT_HOT_KEY_EXCLUSIVE,
            &mut hotkey_ref,
        );

        if status == EVENT_HOT_KEY_EXISTS_ERR {
            return Err(format!(
                "{} is already claimed by another app or macOS Spotlight.\n\
                 Disable it in System Settings -> Keyboard -> Keyboard Shortcuts -> Spotlight,\n\
                 or run with `--hotkey opt+space` / `--hotkey ctrl+space`.",
                preset.label()
            ));
        }

        if status != 0 {
            return Err(format!(
                "RegisterEventHotKey({}) failed with OSStatus {status}",
                preset.label()
            ));
        }
    }

    Ok(HotkeyHandle {
        _handler: handler_ref,
        _hotkey: hotkey_ref,
    })
}
