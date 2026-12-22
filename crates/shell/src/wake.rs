//! Waking from sleep: Windows says the machine has resumed, and Who's playing today? asks again
//! (docs/spec/start-up.md, section 8). It is behind a trait, so that the Dashboard is told the same way however
//! it heard, and a test can tell it without sleeping the machine.
//!
//! On Windows the system's own word is had with `PowerRegisterSuspendResumeNotification`, a callback on a thread of
//! the system's, which needs no window (`WM_POWERBROADCAST` reaches only top-level windows, and winit's hides it).
//! The callback marks the wake and wakes the loop, which asks `Wakes::take` each turn. A Dashboard started with
//! `--allow-toast-posts` also takes a pretended wake from another program (`standin wake`, a `WM_COPYDATA` to the
//! Toast strip's window: `model::post::WAKE_ID`), which goes the same way.
use std::sync::atomic::{AtomicU8, Ordering};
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
    /// The wake waiting, if the machine has woken since this was last asked, and which wake it was.
    fn take(&mut self) -> Option<Wake>;
}

const NO_WAKE: u8 = 0;
const PRETENDED: u8 = 1;
const SYSTEM: u8 = 2;

/// A wake as the value in `Slot`.
fn code(wake: Wake) -> u8 {
    match wake {
        Wake::System => SYSTEM,
        Wake::Pretended => PRETENDED,
    }
}

/// The wake `Slot` holds.
fn decode(code: u8) -> Option<Wake> {
    match code {
        SYSTEM => Some(Wake::System),
        PRETENDED => Some(Wake::Pretended),
        _ => None,
    }
}

/// The wake waiting to be taken: no wake, one pretended, or the system's. Both the wake and where it came from live in
/// one atomic, so a take cannot see one without the other. That value is the whole of the state, so the orderings only
/// have to make the swaps atomic.
struct Slot(AtomicU8);

impl Slot {
    const fn new() -> Self {
        Self(AtomicU8::new(NO_WAKE))
    }

    /// Marks a wake. `fetch_max` keeps the higher: a system wake already waiting is never downgraded by a pretended one
    /// arriving after it, which would leave the display dark.
    fn mark(&self, wake: Wake) {
        self.0.fetch_max(code(wake), Ordering::AcqRel);
    }

    /// Takes the wake waiting, and with it which wake it was, in a single step.
    fn take(&self) -> Option<Wake> {
        decode(self.0.swap(NO_WAKE, Ordering::Acquire))
    }
}

/// Set when the machine has resumed, or a wake was pretended, until it is taken.
static WOKE: Slot = Slot::new();
/// Wakes the Dashboard's loop, from whatever thread heard.
static WAKER: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Marks a wake, and wakes the loop to hear of it.
fn mark(how: &str, wake: Wake) {
    eprintln!("wake: {how} at {:.0} ms", crate::since_start());
    WOKE.mark(wake);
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
        win::light(wake)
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
    fn take(&mut self) -> Option<Wake> {
        WOKE.take()
    }
}

/// A test's: it wakes when the test says, as either kind.
#[derive(Default)]
pub struct FakeWakes {
    pub pending: Option<Wake>,
}

impl Wakes for FakeWakes {
    fn take(&mut self) -> Option<Wake> {
        self.pending.take()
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
    pub fn light(wake: super::Wake) -> super::Lit {
        let automatic = unsafe { IsSystemResumeAutomatic() } != 0;
        if !super::should_light(wake, automatic) {
            eprintln!("wake: the user woke it: the display is already on at {:.0} ms", crate::since_start());
            return super::Lit::Attended;
        }
        // One-shot, not ES_CONTINUOUS: the request is for this wake, not a claim held onward.
        let state = unsafe { SetThreadExecutionState(ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) };
        // `SetThreadExecutionState` does not set the last error on failing, so there is none to report.
        let execution =
            if state == 0 { "execution state failed".to_string() } else { "execution state set".to_string() };
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, dwFlags: MOUSEEVENTF_MOVE, ..Default::default() } },
        };
        let sent = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
        let sent_error = if sent == 0 { Some(std::io::Error::last_os_error()) } else { None };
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
        let mut fake = FakeWakes { pending: Some(Wake::Pretended) };
        assert_eq!(fake.take(), Some(Wake::Pretended));
        assert_eq!(fake.take(), None);
    }

    #[test]
    fn a_system_wake_is_not_downgraded_by_a_pretended_one_after_it() {
        let slot = Slot::new();
        slot.mark(Wake::System);
        slot.mark(Wake::Pretended);
        assert_eq!(slot.take(), Some(Wake::System));
    }

    #[test]
    fn a_system_wake_after_a_pretended_one_is_the_system_s() {
        let slot = Slot::new();
        slot.mark(Wake::Pretended);
        slot.mark(Wake::System);
        assert_eq!(slot.take(), Some(Wake::System));
    }

    #[test]
    fn a_pretended_wake_alone_is_pretended() {
        let slot = Slot::new();
        slot.mark(Wake::Pretended);
        assert_eq!(slot.take(), Some(Wake::Pretended));
    }

    #[test]
    fn a_taken_wake_is_taken_once() {
        let slot = Slot::new();
        slot.mark(Wake::System);
        assert_eq!(slot.take(), Some(Wake::System));
        assert_eq!(slot.take(), None);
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
