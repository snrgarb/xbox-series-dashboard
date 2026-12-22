//! The gamepad, read through XInput so it works whether or not the Dashboard has the foreground: the Guide button
//! has to open the Guide over a game. `XInputGetStateEx` (xinput1_4's ordinal 100) is the call that reports the Guide
//! button, as the theme's docs/research/guide-button-capture.md found. Ctrl+Alt+G stands in for the Guide button on a
//! keyboard, as a tap however long it is held.
//!
//! Everything timed about the pad is timed here, by `Presses`: a held direction's repeats, and the Guide button's
//! tap and hold (docs/spec/guide.md, 7.1). The thread that reads the pads is the one thing that looks at them every
//! few milliseconds whatever is being drawn, and it wakes the Dashboard when there is something to tell it. Which
//! pace a held direction repeats at is the Dashboard's to say (`Pad::set_repeat`).
// Every log line reaches stderr in one write, so two Dashboards appending to one log never tear each other's lines
// (crates/log-line). Defined before the modules, so they all take it rather than std's.
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($arg:tt)*) => {
        log_line::eprintln!($($arg)*)
    };
}

pub mod battery;
#[cfg(windows)]
mod system_battery;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ui::{Button, PadEvent, PadStatus, Press, Repeat};

/// XInput's button bits, and two of our own for the triggers. The Guide button is not among them: it is followed
/// on its own.
const BITS: [(u32, Button); 15] = [
    (0x0001, Button::Up),
    (0x0002, Button::Down),
    (0x0004, Button::Left),
    (0x0008, Button::Right),
    (0x0010, Button::Menu),
    (0x0020, Button::View),
    (0x0040, Button::LeftStick),
    (0x0100, Button::LeftBumper),
    (0x0200, Button::RightBumper),
    (0x1000, Button::A),
    (0x2000, Button::B),
    (0x4000, Button::X),
    (0x8000, Button::Y),
    (LEFT_TRIGGER, Button::LeftTrigger),
    (RIGHT_TRIGGER, Button::RightTrigger),
];
const UP: u32 = 0x0001;
const DOWN: u32 = 0x0002;
const LEFT: u32 = 0x0004;
const RIGHT: u32 = 0x0008;
const GUIDE: u32 = 0x0400;
const LEFT_TRIGGER: u32 = 0x1_0000;
const RIGHT_TRIGGER: u32 = 0x2_0000;
/// Ours: the keyboard's stand-in for the Guide button, which is only ever a tap.
#[cfg_attr(not(windows), allow(dead_code))]
const GUIDE_KEY: u32 = 0x4_0000;
const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
#[cfg_attr(not(windows), allow(dead_code))]
const STICK: i16 = 20000;
#[cfg_attr(not(windows), allow(dead_code))]
const TRIGGER: u8 = 64;

/// A tap of the Guide button is told this long after the button went down, so that a hold shows nothing first.
pub const TAP_AFTER: Duration = Duration::from_millis(300);
/// The Guide button down this long is a hold.
pub const HOLD: Duration = Duration::from_millis(700);

/// Where the Guide button is.
#[derive(Default)]
enum GuideButton {
    #[default]
    Up,
    /// Down since then. `pad`: on a pad, not only on the keyboard.
    Down { since: Instant, pad: bool },
    /// Still down, and the hold has been told.
    Held,
    /// Let go, a tap that is told then.
    Tapped { due: Instant },
}

/// Turns what is held, looked at again and again, into events: a press as a button goes down, more as a direction
/// stays held, a release as it is let go, and the Guide button's tap or hold. Time is whatever `update` is told it
/// is.
#[derive(Default)]
pub struct Presses {
    held: u32,
    repeat: Repeat,
    /// When the held directions last pressed, and whether that was a repeat.
    direction: Option<(Instant, bool)>,
    guide: GuideButton,
}

impl Presses {
    /// How a held direction repeats from here on, one already held too.
    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.repeat = repeat;
    }

    pub fn update(&mut self, buttons: u32, now: Instant) -> Vec<PadEvent> {
        let pressed = buttons & !self.held;
        let released = self.held & !buttons;
        let bits = |mask: u32| BITS.iter().filter(move |(bit, _)| mask & bit != 0).map(|&(_, button)| button);
        let mut out: Vec<PadEvent> = bits(released).map(PadEvent::Release).collect();
        out.extend(bits(pressed).map(|button| PadEvent::Press(Press { button, repeat: false })));
        let directions = buttons & DIRECTIONS;
        if pressed & DIRECTIONS != 0 {
            self.direction = Some((now, false));
        } else if directions == 0 {
            self.direction = None;
        } else if let Some((last, repeated)) = self.direction {
            if now >= last + if repeated { self.repeat.every } else { self.repeat.after } {
                out.extend(bits(directions).map(|button| PadEvent::Press(Press { button, repeat: true })));
                self.direction = Some((now, true));
            }
        }
        self.held = buttons;
        self.guide(buttons, now, &mut out);
        out
    }

    /// The Guide button, as the Bundle judges it (docs/spec/guide.md, 7.1): by when it went down and when it was let
    /// go, so a hold is a hold however late it is looked at.
    fn guide(&mut self, buttons: u32, now: Instant, out: &mut Vec<PadEvent>) {
        let on_pad = buttons & GUIDE != 0;
        let down = buttons & (GUIDE | GUIDE_KEY) != 0;
        self.guide = match std::mem::take(&mut self.guide) {
            // Pressed again before its tap was told: that tap is dropped, as the Bundle drops it.
            GuideButton::Up | GuideButton::Tapped { .. } if down => {
                out.push(PadEvent::GuideDown);
                GuideButton::Down { since: now, pad: on_pad }
            }
            GuideButton::Up => GuideButton::Up,
            GuideButton::Tapped { due } if now >= due => {
                out.push(PadEvent::GuideTap);
                GuideButton::Up
            }
            tapped @ GuideButton::Tapped { .. } => tapped,
            GuideButton::Down { since, pad } => {
                let pad = pad || on_pad;
                let held = pad && now >= since + HOLD;
                if held {
                    out.push(PadEvent::GuideHeld);
                }
                if down {
                    if held {
                        GuideButton::Held
                    } else {
                        GuideButton::Down { since, pad }
                    }
                } else {
                    out.push(PadEvent::Release(Button::Guide));
                    if held {
                        GuideButton::Up
                    } else if now >= since + TAP_AFTER {
                        out.push(PadEvent::GuideTap);
                        GuideButton::Up
                    } else {
                        GuideButton::Tapped { due: since + TAP_AFTER }
                    }
                }
            }
            GuideButton::Held if down => GuideButton::Held,
            GuideButton::Held => {
                out.push(PadEvent::Release(Button::Guide));
                GuideButton::Up
            }
        };
    }
}

/// Follows which pad is the first connected. Its battery is read on a thread of its own (`battery`), told each
/// time this changes.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Default)]
struct Watch {
    /// The first pad connected, by its place among XInput's four.
    first: Option<u32>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Watch {
    /// `first` is the first pad connected now. True when that is another than before, or none where there was one.
    fn update(&mut self, first: Option<u32>) -> bool {
        let changed = first != self.first;
        self.first = first;
        changed
    }
}

/// One pad as XInput reads it: its buttons (the Guide button's bit among them), its triggers and its sticks.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left: (i16, i16),
    pub right: (i16, i16),
}

/// XINPUT_GAMEPAD_TRIGGER_THRESHOLD: a trigger pressed past it is pressed.
const TRIGGER_THRESHOLD: u8 = 30;
/// XINPUT_GAMEPAD_LEFT_THUMB_DEADZONE and the right's: a stick pushed less far than this, any way, is at rest.
const LEFT_DEADZONE: i32 = 7849;
const RIGHT_DEADZONE: i32 = 8689;
/// How far a trigger (of 255) or a stick's axis (of 32767 each way) moves before it counts as moved, not as noise.
const TRIGGER_STEP: i32 = 16;
const STICK_STEP: i32 = 2048;

impl Reading {
    /// Whether someone holds the pad off its rest: a button down, a trigger past its threshold, or a stick pushed past
    /// its deadzone, measured round it as XInput's guidance has, so part way on both axes counts.
    pub fn off_rest(&self) -> bool {
        let pushed = |(x, y): (i16, i16), zone: i32| {
            let (x, y) = (i64::from(x), i64::from(y));
            x * x + y * y > i64::from(zone) * i64::from(zone)
        };
        self.buttons != 0
            || self.left_trigger > TRIGGER_THRESHOLD
            || self.right_trigger > TRIGGER_THRESHOLD
            || pushed(self.left, LEFT_DEADZONE)
            || pushed(self.right, RIGHT_DEADZONE)
    }

    /// Whether someone moved the pad from `before` to this: a button pressed or let go, or a trigger or a stick moved
    /// more than a small step, inside its deadzone or not, so easing one counts and a pad lying still, its readings
    /// jittering, never does.
    pub fn moved_since(&self, before: &Reading) -> bool {
        let moved = |a: i32, b: i32, step: i32| (a - b).abs() > step;
        let axes = [
            (self.left.0, before.left.0),
            (self.left.1, before.left.1),
            (self.right.0, before.right.0),
            (self.right.1, before.right.1),
        ];
        self.buttons != before.buttons
            || moved(self.left_trigger.into(), before.left_trigger.into(), TRIGGER_STEP)
            || moved(self.right_trigger.into(), before.right_trigger.into(), TRIGGER_STEP)
            || axes.iter().any(|&(now, was)| moved(now.into(), was.into(), STICK_STEP))
    }

    /// Whether this reading says someone is using the pad, after `before` (none: the pad had just come): what the
    /// Idle screen counts as input (docs/spec/idle-screen.md).
    pub fn used(&self, before: Option<&Reading>) -> bool {
        self.off_rest() || before.is_some_and(|before| self.moved_since(before))
    }
}

/// What the thread that reads the pads and the one that asks share.
#[derive(Default)]
struct Shared {
    repeat: Mutex<Repeat>,
    status: Mutex<PadStatus>,
    /// When a pad was last used: held off its rest or moved (`Reading::used`).
    used: Mutex<Option<Instant>>,
}

/// The pads, read on a thread of their own every few milliseconds, so a short press is caught however long a frame
/// takes to draw, and the Guide button's 300 ms and 700 ms are told when they are up with no frame being drawn.
pub struct Pad {
    events: std::sync::mpsc::Receiver<PadEvent>,
    shared: Arc<Shared>,
}

/// How often the pads are read.
#[cfg_attr(not(windows), allow(dead_code))]
const READ_EVERY: Duration = Duration::from_millis(4);
/// How often a slot that is not connected is looked at. Asking XInput after an empty slot costs some 200 us, where a
/// pad that answers costs 8, so with one pad among four, asking after all of them every tick would burn about 15% of
/// a core. Microsoft's guidance is to look for new controllers every few seconds rather than every frame; a pad
/// switched on is found within this.
#[cfg_attr(not(windows), allow(dead_code))]
const LOOK_EVERY: Duration = Duration::from_secs(2);

/// Which of XInput's four slots to ask this tick: one with a pad in it every tick, and one without once every
/// `LOOK_EVERY`, so an empty slot costs nothing in between while a pad switched on is still found.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Default)]
struct Slots {
    /// Whether each slot answered the last time it was asked, which is the last tick for one connected.
    connected: [bool; 4],
    /// When each empty slot was last looked at.
    last_look: [Option<Instant>; 4],
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Slots {
    /// Which slots to read now.
    fn due(&self, now: Instant) -> [bool; 4] {
        std::array::from_fn(|slot| {
            self.connected[slot] || self.last_look[slot].is_none_or(|looked| now >= looked + LOOK_EVERY)
        })
    }

    /// What the slots `due` asked said: `Some` for each one read and whether it answered, `None` for one not read.
    fn looked(&mut self, now: Instant, answers: [Option<bool>; 4]) {
        for (slot, answered) in answers.into_iter().enumerate() {
            if let Some(connected) = answered {
                self.connected[slot] = connected;
                if !connected {
                    self.last_look[slot] = Some(now);
                }
            }
        }
    }
}

/// What the slots to ask at `now` said, recorded in `slots` for the next tick: a slot not asked, or one whose pad did
/// not answer, reads as none. The decision is here, apart from XInput, so a test can stand in for it.
#[cfg_attr(not(windows), allow(dead_code))]
fn read_slots(slots: &mut Slots, now: Instant, ask: impl FnOnce([bool; 4]) -> [Option<u16>; 4]) -> [Option<u16>; 4] {
    let due = slots.due(now);
    let readings = ask(due);
    slots.looked(now, std::array::from_fn(|slot| due[slot].then(|| readings[slot].is_some())));
    readings
}

#[cfg_attr(not(windows), allow(dead_code))]
struct Reader {
    #[cfg(windows)]
    get_state: Option<unsafe extern "system" fn(u32, *mut State) -> u32>,
    #[cfg(windows)]
    get_battery: Option<system_battery::XInputBattery>,
}

#[repr(C)]
#[derive(Default)]
#[cfg_attr(not(windows), allow(dead_code))]
struct State {
    packet: u32,
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    left_x: i16,
    left_y: i16,
    right_x: i16,
    right_y: i16,
    // XInputGetStateEx writes a little past the documented state.
    reserved: [u32; 2],
}

impl Pad {
    /// Starts reading. `wake` is called, on the reading thread, after events have been queued and when a pad has
    /// come, gone, or says something else of its battery.
    ///
    /// The first pad's battery is Windows' word (docs/research/pad-battery.md), or `fake`'s where one is given
    /// (`--fake-pad-battery`): read on a thread of its own as a pad connects and once a minute after.
    pub fn start(wake: impl Fn() + Send + 'static, fake: Option<battery::Fake>) -> Self {
        let (sender, events) = std::sync::mpsc::channel();
        let shared = Arc::new(Shared::default());
        let wake = Arc::new(Mutex::new(wake));
        #[cfg(windows)]
        std::thread::Builder::new()
            .name("pad".into())
            .spawn({
                let shared = shared.clone();
                move || {
                    let reader = Reader::new();
                    // The battery's own thread, told which pad is first; it tells the window what it reads.
                    let (tell, news) = std::sync::mpsc::channel();
                    {
                        let (shared, wake, xinput, again) =
                            (shared.clone(), wake.clone(), reader.get_battery, tell.clone());
                        std::thread::Builder::new()
                            .name("pad battery".into())
                            .spawn(move || {
                                let told = move |reading| {
                                    eprintln!("gamepad: battery {}", battery::describe(reading));
                                    shared.status.lock().unwrap().battery = reading;
                                    (wake.lock().unwrap())();
                                };
                                match fake {
                                    Some(fake) => battery::run(news, fake, told),
                                    None => battery::run(news, system_battery::System::new(xinput, again), told),
                                }
                            })
                            .expect("the pad's battery thread starts");
                    }
                    let (mut held, mut watch) = (Presses::default(), Watch::default());
                    let mut slots = Slots::default();
                    let mut last: [Option<Reading>; 4] = [None; 4];
                    loop {
                        let now = Instant::now();
                        let due = slots.due(now);
                        let (buttons, first, readings) = reader.read(due);
                        slots.looked(now, std::array::from_fn(|slot| due[slot].then(|| readings[slot].is_some())));
                        held.set_repeat(*shared.repeat.lock().unwrap());
                        let events = held.update(buttons, now);
                        let mut news = !events.is_empty();
                        for event in events {
                            if sender.send(event).is_err() {
                                return;
                            }
                        }
                        // After the events: whoever sees a pad used also finds the presses it made waiting.
                        let used =
                            readings.iter().zip(&last).any(|(now, was)| now.is_some_and(|n| n.used(was.as_ref())));
                        last = readings;
                        if used {
                            *shared.used.lock().unwrap() = Some(now);
                        }
                        if watch.update(first) {
                            match first {
                                Some(pad) => eprintln!("gamepad: pad {pad} connected"),
                                None => eprintln!("gamepad: none connected"),
                            }
                            let mut status = shared.status.lock().unwrap();
                            status.connected = first.is_some();
                            if first.is_none() {
                                status.battery = None;
                            }
                            drop(status);
                            let _ = tell.send(battery::News::First(first));
                            news = true;
                        }
                        if news {
                            (wake.lock().unwrap())();
                        }
                        std::thread::sleep(READ_EVERY);
                    }
                }
            })
            .expect("the pad thread starts");
        #[cfg(not(windows))]
        let _ = (sender, wake, fake);
        Self { events, shared }
    }

    /// What has happened since the last call.
    pub fn poll(&mut self) -> Vec<PadEvent> {
        self.events.try_iter().collect()
    }

    /// Whether a pad is connected, and what powers the first.
    pub fn status(&self) -> PadStatus {
        *self.shared.status.lock().unwrap()
    }

    /// How a held direction repeats from here on: each screen has its own pace, which the Dashboard knows.
    pub fn set_repeat(&self, repeat: Repeat) {
        *self.shared.repeat.lock().unwrap() = repeat;
    }

    /// When someone last used a pad, whichever window is in front: a button, a trigger past its threshold or a stick
    /// past its deadzone held, or any of them moved (`Reading::used`). None since the start, and anywhere but
    /// Windows. Asked before `poll`, whatever presses that use made are in the `poll` after.
    pub fn last_used(&self) -> Option<Instant> {
        *self.shared.used.lock().unwrap()
    }
}

/// Each pad's buttons as XInput gives them, the Guide button's bit (0x0400) among them, none for a pad not
/// connected: what shell mode's --shell process reads, with no Dashboard running (docs/spec/shell-mode.md). Nothing
/// anywhere but Windows.
pub struct RawPads {
    #[cfg(windows)]
    reader: Reader,
    /// Which slots to ask this call: a pad's every one, an empty slot's every `LOOK_EVERY`.
    slots: Slots,
}

impl Default for RawPads {
    fn default() -> Self {
        Self::new()
    }
}

impl RawPads {
    pub fn new() -> Self {
        Self {
            #[cfg(windows)]
            reader: Reader::new(),
            slots: Slots::default(),
        }
    }

    /// Each pad's buttons this call, none for a slot not asked or a pad not connected: a connected slot is read every
    /// call, an empty one every `LOOK_EVERY` (`Slots`), so an empty slot costs nothing in between while a pad switched
    /// on is still found.
    pub fn read(&mut self) -> [Option<u16>; 4] {
        let now = Instant::now();
        #[cfg(windows)]
        {
            let (reader, slots) = (&self.reader, &mut self.slots);
            read_slots(slots, now, |due| reader.read(due).2.map(|reading| reading.map(|reading| reading.buttons)))
        }
        #[cfg(not(windows))]
        {
            read_slots(&mut self.slots, now, |_| [None; 4])
        }
    }
}

#[cfg(windows)]
impl Reader {
    fn new() -> Self {
        unsafe {
            use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
            let name: Vec<u16> = "xinput1_4.dll".encode_utf16().chain(Some(0)).collect();
            let library = LoadLibraryW(name.as_ptr());
            let find = |name: *const u8| if library.is_null() { None } else { GetProcAddress(library, name) };
            let (state, battery) = (find(100 as *const u8), find(c"XInputGetBatteryInformation".as_ptr().cast()));
            if state.is_none() {
                eprintln!("gamepad: no XInputGetStateEx");
            }
            if battery.is_none() {
                eprintln!("gamepad: no XInputGetBatteryInformation");
            }
            Self {
                get_state: state.map(|f| std::mem::transmute(f)),
                get_battery: battery.map(|f| std::mem::transmute(f)),
            }
        }
    }

    /// Every pad's buttons together, the left stick counting as the d-pad, the first pad connected, and each slot's
    /// reading: only the slots `due` names are asked, and the rest read as empty.
    fn read(&self, due: [bool; 4]) -> (u32, Option<u32>, [Option<Reading>; 4]) {
        let (mut buttons, mut first, mut readings) = (0u32, None, [None; 4]);
        unsafe {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_MENU};
            if let Some(get_state) = self.get_state {
                for user in 0..4 {
                    if !due[user as usize] {
                        continue;
                    }
                    let mut state = State::default();
                    if get_state(user, &mut state) != 0 {
                        continue;
                    }
                    first = first.or(Some(user));
                    readings[user as usize] = Some(Reading {
                        buttons: state.buttons,
                        left_trigger: state.left_trigger,
                        right_trigger: state.right_trigger,
                        left: (state.left_x, state.left_y),
                        right: (state.right_x, state.right_y),
                    });
                    buttons |= state.buttons as u32;
                    buttons |= if state.left_x > STICK {
                        RIGHT
                    } else if state.left_x < -STICK {
                        LEFT
                    } else {
                        0
                    };
                    buttons |= if state.left_y > STICK {
                        UP
                    } else if state.left_y < -STICK {
                        DOWN
                    } else {
                        0
                    };
                    buttons |= if state.left_trigger > TRIGGER { LEFT_TRIGGER } else { 0 };
                    buttons |= if state.right_trigger > TRIGGER { RIGHT_TRIGGER } else { 0 };
                }
            }
            let down = |key: i32| GetAsyncKeyState(key) < 0;
            if down(VK_CONTROL as i32) && down(VK_MENU as i32) && down('G' as i32) {
                buttons |= GUIDE_KEY;
            }
        }
        (buttons, first, readings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u32 = 0x1000;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn press(button: Button) -> PadEvent {
        PadEvent::Press(Press { button, repeat: false })
    }

    fn repeat(button: Button) -> PadEvent {
        PadEvent::Press(Press { button, repeat: true })
    }

    const GUIDE_UP: PadEvent = PadEvent::Release(Button::Guide);

    #[test]
    fn a_button_presses_once_however_long_it_is_held_and_is_released_once() {
        let mut presses = Presses::default();
        let start = Instant::now();
        assert_eq!(presses.update(A, start), [press(Button::A)]);
        assert!(presses.update(A, start + Duration::from_secs(2)).is_empty());
        assert_eq!(presses.update(0, start + Duration::from_secs(3)), [PadEvent::Release(Button::A)]);
        assert!(presses.update(0, start + Duration::from_secs(4)).is_empty());
        assert_eq!(presses.update(A, start + Duration::from_secs(5)), [press(Button::A)]);
    }

    #[test]
    fn a_held_direction_repeats_after_a_pause() {
        let mut presses = Presses::default();
        let (start, pace) = (Instant::now(), Repeat::default());
        assert_eq!(presses.update(RIGHT, start), [press(Button::Right)]);
        assert!(presses.update(RIGHT, start + ms(300)).is_empty());
        assert_eq!(presses.update(RIGHT, start + pace.after), [repeat(Button::Right)]);
        assert!(presses.update(RIGHT, start + pace.after + ms(50)).is_empty());
        assert_eq!(presses.update(RIGHT, start + pace.after + pace.every), [repeat(Button::Right)]);
    }

    #[test]
    fn a_button_pressed_while_a_direction_is_held_does_not_restart_the_repeat() {
        let mut presses = Presses::default();
        let (start, pace) = (Instant::now(), Repeat::default());
        presses.update(RIGHT, start);
        assert_eq!(presses.update(RIGHT | A, start + ms(200)), [press(Button::A)]);
        assert_eq!(presses.update(RIGHT | A, start + pace.after), [repeat(Button::Right)]);
    }

    #[test]
    fn a_held_direction_repeats_at_the_pace_it_is_told() {
        // The Guide's: 700 ms, then every 80 ms.
        let mut presses = Presses::default();
        presses.set_repeat(Repeat::millis(700, 80));
        let start = Instant::now();
        assert_eq!(presses.update(DOWN, start), [press(Button::Down)]);
        assert!(presses.update(DOWN, start + ms(699)).is_empty());
        assert_eq!(presses.update(DOWN, start + ms(700)), [repeat(Button::Down)]);
        assert!(presses.update(DOWN, start + ms(779)).is_empty());
        assert_eq!(presses.update(DOWN, start + ms(780)), [repeat(Button::Down)]);
        assert_eq!(presses.update(DOWN, start + ms(860)), [repeat(Button::Down)]);

        // Home's again, the direction still held: the next repeat is Home's interval after the last.
        presses.set_repeat(Repeat::default());
        assert!(presses.update(DOWN, start + ms(940)).is_empty());
        assert_eq!(presses.update(DOWN, start + ms(980)), [repeat(Button::Down)]);
        assert_eq!(presses.update(0, start + ms(990)), [PadEvent::Release(Button::Down)]);
    }

    #[test]
    fn a_tap_of_the_guide_button_is_told_300_ms_after_the_press() {
        let mut presses = Presses::default();
        let start = Instant::now();
        // Only that it went down: it may yet be a hold.
        assert_eq!(presses.update(GUIDE, start), [PadEvent::GuideDown]);
        assert!(presses.update(GUIDE, start + ms(100)).is_empty());
        assert_eq!(presses.update(0, start + ms(120)), [GUIDE_UP]);
        assert!(presses.update(0, start + ms(299)).is_empty());
        assert_eq!(presses.update(0, start + ms(300)), [PadEvent::GuideTap]);
        assert!(presses.update(0, start + ms(2000)).is_empty());
    }

    #[test]
    fn a_tap_let_go_after_300_ms_is_told_as_it_is_let_go() {
        let mut presses = Presses::default();
        let start = Instant::now();
        presses.update(GUIDE, start);
        assert!(presses.update(GUIDE, start + ms(500)).is_empty());
        assert_eq!(presses.update(0, start + ms(699)), [GUIDE_UP, PadEvent::GuideTap]);
        assert!(presses.update(0, start + ms(1000)).is_empty());
    }

    #[test]
    fn the_guide_button_down_700_ms_is_a_hold_and_no_tap() {
        let mut presses = Presses::default();
        let start = Instant::now();
        presses.update(GUIDE, start);
        assert!(presses.update(GUIDE, start + ms(699)).is_empty());
        assert_eq!(presses.update(GUIDE, start + ms(700)), [PadEvent::GuideHeld]);
        // Once, however long it stays down, and letting go is only that.
        assert!(presses.update(GUIDE, start + ms(3000)).is_empty());
        assert_eq!(presses.update(0, start + ms(3100)), [GUIDE_UP]);
        assert!(presses.update(0, start + ms(5000)).is_empty());
    }

    #[test]
    fn a_hold_is_judged_by_the_clock_however_late_the_button_is_looked_at() {
        let mut presses = Presses::default();
        let start = Instant::now();
        presses.update(GUIDE, start);
        // Not looked at between the press and a release 800 ms later.
        assert_eq!(presses.update(0, start + ms(800)), [PadEvent::GuideHeld, GUIDE_UP]);
        assert!(presses.update(0, start + ms(2000)).is_empty());
    }

    #[test]
    fn the_guide_button_pressed_again_before_its_tap_is_told_drops_that_tap() {
        let mut presses = Presses::default();
        let start = Instant::now();
        presses.update(GUIDE, start);
        assert_eq!(presses.update(0, start + ms(100)), [GUIDE_UP]);
        assert_eq!(presses.update(GUIDE, start + ms(200)), [PadEvent::GuideDown]);
        assert!(presses.update(GUIDE, start + ms(400)).is_empty());
        assert_eq!(presses.update(0, start + ms(450)), [GUIDE_UP]);
        assert_eq!(presses.update(0, start + ms(500)), [PadEvent::GuideTap]);
    }

    #[test]
    fn other_buttons_go_on_as_they_do_while_the_guide_button_is_down() {
        let mut presses = Presses::default();
        let start = Instant::now();
        assert_eq!(presses.update(GUIDE, start), [PadEvent::GuideDown]);
        assert_eq!(presses.update(GUIDE | A, start + ms(100)), [press(Button::A)]);
        assert_eq!(presses.update(GUIDE, start + ms(700)), [PadEvent::Release(Button::A), PadEvent::GuideHeld]);
    }

    #[test]
    fn the_keyboards_guide_button_is_a_tap_however_long_it_is_held() {
        let mut presses = Presses::default();
        let start = Instant::now();
        assert_eq!(presses.update(GUIDE_KEY, start), [PadEvent::GuideDown]);
        assert!(presses.update(GUIDE_KEY, start + ms(2000)).is_empty());
        assert_eq!(presses.update(0, start + ms(2100)), [GUIDE_UP, PadEvent::GuideTap]);
    }

    /// What the slots asked by `due` answered: the ones in `connected` did, the others did not, the rest were not
    /// asked.
    fn answers(due: [bool; 4], connected: &[u32]) -> [Option<bool>; 4] {
        std::array::from_fn(|slot| due[slot].then(|| connected.contains(&(slot as u32))))
    }

    #[test]
    fn a_connected_slot_is_read_every_tick() {
        let start = Instant::now();
        let mut slots = Slots::default();
        slots.looked(start, answers(slots.due(start), &[2]));
        for tick in 1..100 {
            let now = start + READ_EVERY * tick;
            assert_eq!(slots.due(now), [false, false, true, false]);
            slots.looked(now, answers(slots.due(now), &[2]));
        }
    }

    #[test]
    fn an_empty_slot_is_read_once_then_not_again_until_two_seconds_later() {
        let start = Instant::now();
        let mut slots = Slots::default();
        assert_eq!(slots.due(start), [true; 4], "nothing looked at yet: all four");
        slots.looked(start, answers(slots.due(start), &[0]));
        let before = start + LOOK_EVERY - READ_EVERY;
        assert_eq!(slots.due(before), [true, false, false, false]);
        slots.looked(before, answers(slots.due(before), &[0]));
        assert_eq!(slots.due(start + LOOK_EVERY), [true; 4]);
    }

    #[test]
    fn a_slot_that_answers_is_read_every_tick_from_then() {
        let start = Instant::now();
        let mut slots = Slots::default();
        slots.looked(start, answers(slots.due(start), &[]));
        let at = start + LOOK_EVERY;
        assert_eq!(slots.due(at), [true; 4]);
        slots.looked(at, answers([true; 4], &[3]));
        assert_eq!(slots.due(at + READ_EVERY), [false, false, false, true]);
        assert_eq!(slots.due(at + ms(1900)), [false, false, false, true]);
    }

    #[test]
    fn a_slot_that_stops_answering_is_looked_at_again_only_after_two_seconds() {
        let start = Instant::now();
        let mut slots = Slots::default();
        slots.looked(start, answers(slots.due(start), &[1]));
        let gone = start + READ_EVERY;
        assert_eq!(slots.due(gone), [false, true, false, false]);
        slots.looked(gone, answers(slots.due(gone), &[]));
        assert_eq!(slots.due(gone + READ_EVERY), [false; 4]);
        assert!(!slots.due(gone + LOOK_EVERY - READ_EVERY)[1]);
        assert!(slots.due(gone + LOOK_EVERY)[1]);
    }

    #[test]
    fn with_no_pad_connected_all_four_slots_are_looked_at_every_two_seconds() {
        let start = Instant::now();
        let mut slots = Slots::default();
        slots.looked(start, answers(slots.due(start), &[]));
        let mut at = start;
        for _ in 0..3 {
            for tick in 1..LOOK_EVERY.as_millis() as u64 / READ_EVERY.as_millis() as u64 {
                assert_eq!(slots.due(at + READ_EVERY * tick as u32), [false; 4]);
            }
            at += LOOK_EVERY;
            assert_eq!(slots.due(at), [true; 4]);
            slots.looked(at, answers([true; 4], &[]));
        }
    }

    /// What the slots asked by `due` said: the pads in `pads`, nothing for the other slots asked, and the rest not
    /// asked.
    fn answering(due: [bool; 4], pads: &[(usize, u16)]) -> [Option<u16>; 4] {
        std::array::from_fn(|slot| {
            due[slot].then(|| pads.iter().find(|&&(pad, _)| pad == slot).map(|&(_, buttons)| buttons)).flatten()
        })
    }

    #[test]
    fn raw_pads_read_a_connected_slot_every_call_and_an_empty_one_once_every_two_seconds() {
        let start = Instant::now();
        let mut slots = Slots::default();
        let (a, b) = (A as u16, 0x2000);
        let pad = [(1, a)];
        // Nothing looked at yet: all four are asked, and the pad in slot 1 answers.
        assert_eq!(read_slots(&mut slots, start, |due| answering(due, &pad)), [None, Some(a), None, None]);
        // Every call after, the pad is read; the empty slots are not asked, so they read as none.
        let ticks = LOOK_EVERY.as_millis() as u32 / READ_EVERY.as_millis() as u32;
        for tick in 1..ticks - 1 {
            let now = start + READ_EVERY * tick;
            assert_eq!(read_slots(&mut slots, now, |due| answering(due, &pad)), [None, Some(a), None, None]);
        }
        // Two seconds after the first look the empty slots are asked again: a pad switched on in slot 2 shows then,
        // and not on the call before.
        let switched = [(1, a), (2, b)];
        let before = start + READ_EVERY * (ticks - 1);
        assert_eq!(read_slots(&mut slots, before, |due| answering(due, &switched)), [None, Some(a), None, None]);
        let look = start + READ_EVERY * ticks;
        assert_eq!(read_slots(&mut slots, look, |due| answering(due, &switched)), [None, Some(a), Some(b), None]);
        // Having answered, it is read every call from then.
        let next = look + READ_EVERY;
        assert_eq!(read_slots(&mut slots, next, |due| answering(due, &switched)), [None, Some(a), Some(b), None]);
    }

    #[test]
    fn a_pad_connecting_and_leaving_is_told_once_each() {
        let mut watch = Watch::default();
        assert!(!watch.update(None));
        assert!(watch.update(Some(1)));
        assert!(!watch.update(Some(1)));
        // Another pad is the first now: news, so its battery is read at once.
        assert!(watch.update(Some(2)));
        assert!(watch.update(None));
        assert!(!watch.update(None));
    }

    #[test]
    fn a_pad_held_off_its_rest_is_in_use_and_one_at_rest_is_not() {
        let rest = Reading::default();
        assert!(!rest.used(None) && !rest.used(Some(&rest)));
        // A button, the Guide button's bit among them.
        assert!(Reading { buttons: 0x0400, ..rest }.used(Some(&rest)));
        // A trigger past its threshold, not at it.
        assert!(!Reading { left_trigger: 30, ..rest }.off_rest());
        assert!(Reading { right_trigger: 31, ..rest }.off_rest());
        // A stick past its deadzone round it: part way on both axes counts, where neither alone would.
        assert!(!Reading { left: (7000, 0), ..rest }.off_rest());
        assert!(Reading { left: (6000, 6000), ..rest }.off_rest());
        assert!(!Reading { right: (8689, 0), ..rest }.off_rest());
        assert!(Reading { right: (0, -8690), ..rest }.off_rest());
    }

    #[test]
    fn a_pad_moved_inside_its_deadzone_is_in_use_and_one_jittering_is_not() {
        let lying = Reading { left: (1200, -900), right: (300, 400), left_trigger: 3, ..Reading::default() };
        let jitter = Reading { left: (1300, -1000), right: (250, 450), left_trigger: 10, ..lying };
        assert!(!jitter.used(Some(&lying)));
        // Eased a little more than a step, inside the deadzone still.
        assert!(Reading { left: (1200 + 2049, -900), ..lying }.used(Some(&lying)));
        assert!(Reading { left_trigger: 3 + 17, ..lying }.used(Some(&lying)));
        // A pad that has just come counts only if it is held.
        assert!(!lying.used(None));
    }
}
