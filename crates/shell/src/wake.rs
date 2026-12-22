//! Waking from sleep: Windows says the machine has resumed, and Who's playing today? asks again
//! (docs/spec/start-up.md, section 8). It is behind a trait, so that the Dashboard is told the same way however
//! it heard, and a test can tell it without sleeping the machine.
//!
//! On Windows the system's own word is had with `PowerRegisterSuspendResumeNotification`, a callback on a thread of
//! the system's, which needs no window (`WM_POWERBROADCAST` reaches only top-level windows, and winit's hides it).
//! The callback marks the wake and wakes the loop, which asks `Wakes::woke` each turn. A Dashboard started with
//! `--allow-toast-posts` also takes a pretended wake from another program (`standin wake`, a `WM_COPYDATA` to the
//! Toast strip's window: `model::post::WAKE_ID`), which goes the same way.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Which wake it was: the system's own, or one another program pretended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wake {
    /// The system reported the machine resuming from sleep.
    System,
    /// Another program pretended a wake (`standin wake`), as a test does: nobody is there.
    Pretended,
}

/// Whether a wake should turn the display on: only the system's own, and only while Windows still says the resume
/// was automatic (Wake-on-LAN or a timer, with nobody there to turn the display on). A keyboard or controller wake is
/// the user's, and Windows has already lit the display; a pretended wake must leave the machine alone.
pub fn should_light(wake: Wake, automatic: bool) -> bool {
    wake == Wake::System && automatic
}

/// What `light_display` did, for the caller to see.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lit {
    /// The display was asked to come on and input was injected.
    On,
    /// The user woke it (or was already there): the display is on, and nothing was done.
    Attended,
    /// A pretended wake: the display left alone.
    Pretended,
    /// Not Windows: there is no display to light.
    Elsewhere,
}

/// What tells the Dashboard that the machine has woken from sleep.
pub trait Wakes {
    /// Whether the machine has woken since this was last asked.
    fn woke(&mut self) -> bool;

    /// Which wake `woke` last took. Read right after it says `true`.
    fn source(&self) -> Wake {
        Wake::System
    }
}

/// Set when the machine has resumed, or a wake was pretended, until it is taken.
static WOKE: AtomicBool = AtomicBool::new(false);
/// Whether the wake waiting in `WOKE` was the system's (`true`) or pretended (`false`).
static SYSTEM: AtomicBool = AtomicBool::new(true);
/// Wakes the Dashboard's loop, from whatever thread heard.
static WAKER: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Marks a wake, and wakes the loop to hear of it.
fn mark(how: &str, wake: Wake) {
    eprintln!("wake: {how} at {:.0} ms", crate::since_start());
    SYSTEM.store(wake == Wake::System, Ordering::Relaxed);
    WOKE.store(true, Ordering::Relaxed);
    if let Some(wake) = WAKER.get() {
        wake();
    }
}

/// A wake pretended by another program: what `standin wake` posts to a Dashboard that takes posts.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn pretend() {
    mark("woken by a post, as from sleep", Wake::Pretended);
}

/// Turns the display on after a wake the system reported with nobody yet there. A wake the user made, or one that was
/// pretended, is left alone. On Windows this asks for the display and injects one mouse move of nothing, which the
/// session counts as the user being back, so the display comes on and the unattended sleep timer stops; anywhere else
/// there is nothing to do. Says in the log which way it went, one line per wake.
pub fn light_display(wake: Wake) -> Lit {
    if wake == Wake::Pretended {
        eprintln!("wake: pretended: the display left alone at {:.0} ms", crate::since_start());
        return Lit::Pretended;
    }
    #[cfg(windows)]
    {
        win::light()
    }
    #[cfg(not(windows))]
    {
        eprintln!(
            "wake: the system woke it, but this is not Windows: the display left alone at {:.0} ms",
            crate::since_start()
        );
        Lit::Elsewhere
    }
}

/// The system's word. Made once; anywhere but Windows it never hears anything.
pub struct SystemWakes {
    #[cfg(windows)]
    _registration: Option<win::Registration>,
}

impl SystemWakes {
    /// Listens for the machine resuming from sleep; `wake` is called, on whatever thread heard, as it does.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let _ = WAKER.set(Box::new(wake));
        Self {
            #[cfg(windows)]
            _registration: win::Registration::new(),
        }
    }
}

impl Wakes for SystemWakes {
    fn woke(&mut self) -> bool {
        WOKE.swap(false, Ordering::Relaxed)
    }

    fn source(&self) -> Wake {
        if SYSTEM.load(Ordering::Relaxed) {
            Wake::System
        } else {
            Wake::Pretended
        }
    }
}

/// A test's: it wakes when the test says.
#[derive(Default)]
pub struct FakeWakes {
    pub pending: bool,
}

impl Wakes for FakeWakes {
    fn woke(&mut self) -> bool {
        std::mem::take(&mut self.pending)
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
    use windows_sys::Win32::System::Power::{
        IsSystemResumeAutomatic, PowerRegisterSuspendResumeNotification, PowerUnregisterSuspendResumeNotification,
        SetThreadExecutionState, DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
        HPOWERNOTIFY,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
    };

    /// Turns the display on after a system resume with nobody yet there: asks the display to stay on, then injects one
    /// mouse move of nothing, which the session counts as the user being back. Says which way it went.
    pub fn light() -> super::Lit {
        let automatic = unsafe { IsSystemResumeAutomatic() } != 0;
        if !super::should_light(super::Wake::System, automatic) {
            eprintln!("wake: the user woke it: the display is already on at {:.0} ms", crate::since_start());
            return super::Lit::Attended;
        }
        // One-shot, not ES_CONTINUOUS: the request is for this wake, not a claim held onward.
        let state = unsafe { SetThreadExecutionState(ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) };
        let state_error = if state == 0 { Some(std::io::Error::last_os_error()) } else { None };
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, dwFlags: MOUSEEVENTF_MOVE, ..Default::default() } },
        };
        let sent = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
        let sent_error = if sent == 0 { Some(std::io::Error::last_os_error()) } else { None };
        let execution = match state_error {
            Some(error) => format!("execution state failed: {error}"),
            None => "execution state set".to_string(),
        };
        match sent_error {
            Some(error) => eprintln!(
                "wake: unattended (Wake-on-LAN or a timer): turning the display on at {:.0} ms \
                 (SendInput failed: {error}, {execution})",
                crate::since_start()
            ),
            None => eprintln!(
                "wake: unattended (Wake-on-LAN or a timer): turning the display on at {:.0} ms \
                 (SendInput {sent} of 1, {execution})",
                crate::since_start()
            ),
        }
        super::Lit::On
    }

    /// The callback's registration, given up as it is dropped.
    pub struct Registration {
        handle: HPOWERNOTIFY,
        /// Where the system finds the callback: it must outlive the registration.
        _parameters: Box<DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS>,
    }

    /// Called by the system on a thread of its own. A resume is told twice when someone is there to see it
    /// (automatic, then the one the user woke); the first is enough, and a second wake while Who's playing today?
    /// already asks does nothing.
    unsafe extern "system" fn callback(_: *const c_void, kind: u32, _: *const c_void) -> u32 {
        if kind == PBT_APMRESUMEAUTOMATIC {
            super::mark("the machine woke from sleep", super::Wake::System);
        } else if kind == PBT_APMRESUMESUSPEND {
            eprintln!("wake: the user is back at {:.0} ms", crate::since_start());
        }
        0
    }

    impl Registration {
        pub fn new() -> Option<Self> {
            let mut parameters =
                Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS { Callback: Some(callback), Context: null_mut() });
            let mut handle: *mut c_void = null_mut();
            let recipient = &mut *parameters as *mut DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS as HANDLE;
            let error =
                unsafe { PowerRegisterSuspendResumeNotification(DEVICE_NOTIFY_CALLBACK, recipient, &mut handle) };
            if error != ERROR_SUCCESS {
                eprintln!("wake: can't hear of waking from sleep (error {error})");
                return None;
            }
            Some(Self { handle: handle as HPOWERNOTIFY, _parameters: parameters })
        }
    }

    impl Drop for Registration {
        fn drop(&mut self) {
            unsafe { PowerUnregisterSuspendResumeNotification(self.handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wake_is_heard_once() {
        let mut fake = FakeWakes { pending: true };
        assert!(fake.woke());
        assert!(!fake.woke());
    }

    #[test]
    fn only_an_unattended_system_wake_lights_the_display() {
        assert!(should_light(Wake::System, true));
        assert!(!should_light(Wake::System, false));
        assert!(!should_light(Wake::Pretended, true));
        assert!(!should_light(Wake::Pretended, false));
    }

    #[test]
    fn a_pretended_wake_is_left_alone() {
        assert_eq!(light_display(Wake::Pretended), Lit::Pretended);
    }
}
