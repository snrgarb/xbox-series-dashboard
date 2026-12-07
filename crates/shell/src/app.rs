//! An App started from My games & apps, followed for a moment after its start (docs/spec/apps.md): its window is put
//! in front once it shows. Windows gives a newly started program the foreground only when the program that started
//! it has had the user's input, and the Dashboard's comes from the pad through XInput, which Windows does not count:
//! on the TV PC an App could come up behind Home's window (2026-11-23, the Xbox app and Settings). The App's window
//! is found by what it is: a Store app's by its package family (its frame is ApplicationFrameHost's, the app's own
//! window a child of it), a program's by the program's path.
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// How long an App asked to close has before what is left of it is ended.
pub const QUIT_GRACE: Duration = Duration::from_secs(3);

/// The process ids the Dashboard itself started for each App, and a generation a new launch bumps: a Quit waiting to
/// end an App that has closed its window is cancelled if the App is started again first.
#[derive(Debug, Default)]
pub struct Launches {
    apps: HashMap<i64, Launch>,
}

#[derive(Debug, Default)]
struct Launch {
    pids: Vec<u32>,
    generation: u64,
}

impl Launches {
    /// Records the pids the Dashboard started for `app`, as a new launch, and returns its generation.
    pub fn started(&mut self, app: i64, pids: Vec<u32>) -> u64 {
        let launch = self.apps.entry(app).or_default();
        launch.generation += 1;
        launch.pids = pids;
        launch.generation
    }

    /// The generation of the App's latest launch, if the Dashboard started it.
    pub fn generation(&self, app: i64) -> Option<u64> {
        self.apps.get(&app).map(|launch| launch.generation)
    }

    /// The pids to end if `generation` is still the App's latest launch, as it was when Quit was asked: None when the
    /// App has been started again since, which cancels that pending end.
    pub fn pids_if(&self, app: i64, generation: u64) -> Option<&[u32]> {
        self.apps.get(&app).filter(|launch| launch.generation == generation).map(|launch| launch.pids.as_slice())
    }
}

fn launches() -> &'static Mutex<Launches> {
    static LAUNCHES: OnceLock<Mutex<Launches>> = OnceLock::new();
    LAUNCHES.get_or_init(|| Mutex::new(Launches::default()))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Records the process ids the Dashboard itself started when it started `app`.
pub fn started(app: &model::App, pids: Vec<u32>) -> u64 {
    lock(launches()).started(app.id, pids)
}

/// The process ids of the App on this machine now, whatever started them: empty anywhere but Windows.
pub fn pids_of(app: &model::App) -> Vec<u32> {
    #[cfg(windows)]
    {
        win::matching_pids(&Whose::of(app))
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Vec::new()
    }
}

/// What a Quit that waited its grace does. Leaving is the answer wherever what to end is not certain.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending<'a> {
    /// The App is left as it is, and this is why.
    Leave(&'static str),
    /// These are the process ids the Dashboard started, and the App showed no window: end them.
    End(&'a [u32]),
}

/// The decision after the grace: end only the process ids the Dashboard itself started, and never while a window is
/// still up (a "save changes?" prompt, or an App that would not close, is left running). A launch started again in
/// the meantime has cancelled this pending end.
#[cfg_attr(not(windows), allow(dead_code))]
fn ending<'a>(has_window: bool, launched: Option<&'a [u32]>) -> Ending<'a> {
    if has_window {
        return Ending::Leave("still has a window after the close request: left running");
    }
    match launched {
        None => Ending::Leave("it was started again: the pending end is cancelled"),
        Some([]) => Ending::Leave("the Dashboard started no process of it: left running"),
        Some(pids) => Ending::End(pids),
    }
}

/// A parked thread waits, with the reason Suspended (`KTHREAD_STATE` and `KWAIT_REASON`). Windows parks a Store app
/// it has closed but not ended this way, so every thread of it sits here until it is next started (#352).
const THREAD_WAITING: u32 = 5;
const WAIT_REASON_SUSPENDED: u32 = 5;

/// Whether a process is suspended: every thread it has is parked. None when it reports no threads, or is not in the
/// snapshot at all, which the App's decision counts as awake.
#[cfg_attr(not(windows), allow(dead_code))]
fn all_suspended(threads: &[(u32, u32)]) -> Option<bool> {
    if threads.is_empty() {
        return None;
    }
    Some(threads.iter().all(|&(state, reason)| state == THREAD_WAITING && reason == WAIT_REASON_SUSPENDED))
}

/// Whether an App is running: it has a window up, and one of the processes behind its windows is not suspended. A
/// process not found, or one with no threads reported, counts as awake: better to show an App that may have gone
/// than to hide one that is running (#352).
#[cfg_attr(not(windows), allow(dead_code))]
fn is_running(has_window: bool, processes: &[Option<bool>]) -> bool {
    has_window && processes.iter().any(|suspended| *suspended != Some(true))
}

/// How long after its start an App's window is looked for.
pub const FOLLOW_FOR: Duration = Duration::from_secs(20);
/// How often it is looked for.
pub const LOOK_EVERY: Duration = Duration::from_millis(150);
/// How long its window stays in front before the App is let go: a splash that hands over to the App's own window
/// is followed to that one.
pub const SETTLED: Duration = Duration::from_millis(1500);

/// What an App's window is known by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Whose {
    /// A packaged app's windows: its package family, the Application User Model ID up to its `!`.
    Package(String),
    /// A program's windows: the program's full path, as the process's image is named, in lower case.
    Program(String),
}

impl Whose {
    /// What the App's windows are known by, from its kind and target (`model::App`).
    pub fn of(app: &model::App) -> Self {
        match app.kind {
            model::AppKind::Store => Self::Package(app.target.split('!').next().unwrap_or(&app.target).to_lowercase()),
            model::AppKind::Program => {
                Self::Program(app.target.trim().trim_matches('"').replace('/', "\\").to_lowercase())
            }
        }
    }

    /// Whether a process of this package family (lower case, empty for none) and image path is the App's.
    pub fn is(&self, family: &str, image: &str) -> bool {
        match self {
            Self::Package(want) => !family.is_empty() && family.eq_ignore_ascii_case(want),
            Self::Program(want) => image.eq_ignore_ascii_case(want),
        }
    }
}

/// An App just started, followed until its window has been in front for [`SETTLED`] or [`FOLLOW_FOR`] has passed.
pub struct Started {
    name: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    whose: Whose,
    since: std::time::Instant,
    #[cfg_attr(not(windows), allow(dead_code))]
    in_front_since: Option<std::time::Instant>,
    /// How many times its window has been put in front: the log says the first and every tenth.
    #[cfg_attr(not(windows), allow(dead_code))]
    tries: u32,
}

impl Started {
    pub fn new(app: &model::App) -> Self {
        Self {
            name: app.name.clone(),
            whose: Whose::of(app),
            since: std::time::Instant::now(),
            in_front_since: None,
            tries: 0,
        }
    }

    /// One look: its window put in front if it has shown and is not. False once it is no longer followed.
    pub fn tick(&mut self) -> bool {
        if self.since.elapsed() >= FOLLOW_FOR {
            eprintln!(
                "apps: {} showed no window in front in {} s: no longer followed",
                self.name,
                FOLLOW_FOR.as_secs()
            );
            return false;
        }
        self.look()
    }

    #[cfg(not(windows))]
    fn look(&mut self) -> bool {
        false
    }

    #[cfg(windows)]
    fn look(&mut self) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        let Some(window) = win::window_of(&self.whose) else {
            self.in_front_since = None;
            return true;
        };
        let front = unsafe { GetForegroundWindow() };
        if front == window {
            let since = *self.in_front_since.get_or_insert_with(std::time::Instant::now);
            if since.elapsed() >= SETTLED {
                eprintln!("apps: {} in front: {}", self.name, unsafe { crate::describe(window) });
                return false;
            }
            return true;
        }
        self.in_front_since = None;
        let taken = unsafe { win::bring_in_front(window) };
        self.tries += 1;
        if self.tries % 10 != 1 {
            return true;
        }
        eprintln!(
            "apps: {}'s window up at {} ms, not in front ({} is): put in front: {taken} (try {})",
            self.name,
            self.since.elapsed().as_millis(),
            unsafe { crate::describe(front) },
            self.tries
        );
        true
    }
}

/// The App's window highest on the desktop, if one is up; null if none, and anywhere but Windows.
pub fn window(app: &model::App) -> *mut std::ffi::c_void {
    #[cfg(windows)]
    {
        win::window_of(&Whose::of(app)).unwrap_or(std::ptr::null_mut())
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        std::ptr::null_mut()
    }
}

/// The Apps started from the Dashboard whose window is up, by their ids (#345): the Guide lists them as running. A
/// window alone is not enough: Windows leaves a closed Store app's frame up, cloaked by the shell and suspended, so
/// an App also needs a process behind its window that is not suspended (#352).
pub fn running(apps: &[model::App]) -> Vec<i64> {
    #[cfg(windows)]
    {
        apps.iter().filter(|app| app.last_opened > 0 && win::running(&Whose::of(app))).map(|app| app.id).collect()
    }
    #[cfg(not(windows))]
    {
        let _ = apps;
        Vec::new()
    }
}

/// Asks the App's windows to close, as their close button does (Quit in its menu in the Guide). How many were asked.
pub fn quit(app: &model::App) -> usize {
    #[cfg(windows)]
    {
        let windows = win::windows_of(&Whose::of(app));
        for &window in &windows {
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                    window,
                    windows_sys::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                    0,
                    0,
                )
            };
        }
        eprintln!("apps: {} asked to close: {} windows", app.name, windows.len());
        // Only what the Dashboard itself started is ended, and only if the App shows no window after the grace: an
        // App that only hides its window when closed (the Xbox app keeps running in the tray) is quit for real, as
        // the user asked (2026-11-24); an instance the user started outside the Dashboard is not the Dashboard's.
        let Some(generation) = lock(launches()).generation(app.id) else {
            eprintln!("apps: {} was not started by the Dashboard: it is left alone", app.name);
            return windows.len();
        };
        let (whose, name, app) = (Whose::of(app), app.name.clone(), app.clone());
        let _ = std::thread::Builder::new().name("app quit".into()).spawn(move || {
            std::thread::sleep(QUIT_GRACE);
            let launched = lock(launches()).pids_if(app.id, generation).map(<[u32]>::to_vec);
            let has_window = !window(&app).is_null();
            match ending(has_window, launched.as_deref()) {
                Ending::Leave(why) => eprintln!("apps: {} {why}", app.name),
                Ending::End(pids) => {
                    let ended = win::end_pids(&whose, pids);
                    if ended.is_empty() {
                        eprintln!("apps: {name} has closed");
                    } else {
                        eprintln!(
                            "apps: {name} stayed running {} s after it was asked to close: ended {}",
                            QUIT_GRACE.as_secs(),
                            ended.join(", ")
                        );
                    }
                }
            }
        });
        windows.len()
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        0
    }
}

/// Puts the App's window in front, as A on it in the Guide or on its tile asks. Whether it is in front after.
pub fn show(app: &model::App, window: *mut std::ffi::c_void) -> bool {
    #[cfg(windows)]
    unsafe {
        let taken = win::bring_in_front(window as _);
        eprintln!("apps: {} running: put in front: {taken}", app.name);
        taken
    }
    #[cfg(not(windows))]
    {
        let _ = (app, window);
        false
    }
}

/// Home's window in front of whatever is (an App), as Home chosen in the Guide with no game running asks; nothing if
/// it is in front already. Whether it is in front after.
pub fn home_in_front(home: *mut std::ffi::c_void) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        let front = GetForegroundWindow();
        if std::ptr::eq(front, home) {
            return true;
        }
        let taken = win::bring_in_front(home as _);
        eprintln!("apps: Home's window in front of {}: {taken}", crate::describe(front));
        taken
    }
    #[cfg(not(windows))]
    {
        let _ = home;
        true
    }
}

#[cfg(windows)]
mod win {
    use super::Whose;
    use std::collections::HashMap;
    use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
    use windows::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;
    use windows::Win32::System::WindowsProgramming::{SYSTEM_PROCESS_INFORMATION, SYSTEM_THREAD_INFORMATION};
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows_sys::Win32::Storage::Packaging::Appx::GetPackageFamilyName;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// The process's package family, lower case ("" for a process of no package), and its image's path, lower case.
    unsafe fn process_of(window: HWND) -> (String, String) {
        let mut pid = 0;
        GetWindowThreadProcessId(window, &mut pid);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return (String::new(), String::new());
        }
        let what = what_process(process);
        CloseHandle(process);
        what
    }

    /// Every process that is the App's now, of its package family or of its program: pids anything started.
    pub fn matching_pids(whose: &Whose) -> Vec<u32> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
        };
        let mut pids = Vec::new();
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return pids;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let own = std::process::id();
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more {
                let pid = entry.th32ProcessID;
                if pid != own && pid != 0 {
                    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                    if !process.is_null() {
                        let (family, image) = what_process(process);
                        if whose.is(&family, &image) {
                            pids.push(pid);
                        }
                        CloseHandle(process);
                    }
                }
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        pids
    }

    /// Ends these pids, and only if each is still the App's (a pid given up and taken by another program is left
    /// alone). Their names and pids, for the log.
    pub fn end_pids(whose: &Whose, pids: &[u32]) -> Vec<String> {
        use windows_sys::Win32::System::Threading::{TerminateProcess, PROCESS_TERMINATE};
        let mut ended = Vec::new();
        for &pid in pids {
            if pid == 0 || pid == std::process::id() {
                continue;
            }
            unsafe {
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, 0, pid);
                if process.is_null() {
                    continue;
                }
                let (family, image) = what_process(process);
                if whose.is(&family, &image) && TerminateProcess(process, 1) != 0 {
                    let name = image.rsplit(['\\', '/']).next().filter(|name| !name.is_empty()).unwrap_or("process");
                    ended.push(format!("{name} (pid {pid})"));
                }
                CloseHandle(process);
            }
        }
        ended
    }

    /// A process's package family, lower case ("" for none), and its image's path, lower case.
    unsafe fn what_process(process: windows_sys::Win32::Foundation::HANDLE) -> (String, String) {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        let family = if GetPackageFamilyName(process, &mut len, name.as_mut_ptr()) == 0 {
            String::from_utf16_lossy(&name[..len.saturating_sub(1) as usize]).to_lowercase()
        } else {
            String::new()
        };
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let image = if QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) != 0 {
            String::from_utf16_lossy(&path[..len as usize]).to_lowercase()
        } else {
            String::new()
        };
        (family, image)
    }

    /// A window of the App's; the process ids of the App's own behind it were what judged it.
    pub(super) struct Found {
        pub(super) window: HWND,
    }

    struct Search<'a> {
        whose: &'a Whose,
        found: Vec<Found>,
        /// Whether Quit asked for every window that is up, not just the highest.
        all: bool,
        /// One snapshot of the system's processes, read when the first candidate window is found.
        suspended: Option<HashMap<u32, bool>>,
    }

    struct Child<'a> {
        whose: &'a Whose,
        pids: Vec<u32>,
    }

    unsafe extern "system" fn each_child(child: HWND, lparam: LPARAM) -> i32 {
        let search = &mut *(lparam as *mut Child);
        let (family, image) = process_of(child);
        if search.whose.is(&family, &image) {
            let mut pid = 0;
            GetWindowThreadProcessId(child, &mut pid);
            search.pids.push(pid);
            return 0;
        }
        1
    }

    /// The App's own process ids behind `window`: its process if the window is its own, else those of the windows
    /// under it (a Store app's frame belongs to ApplicationFrameHost, and the app's window is a child of it).
    unsafe fn owner_pids(window: HWND, whose: &Whose) -> Vec<u32> {
        let (family, image) = process_of(window);
        if whose.is(&family, &image) {
            let mut pid = 0;
            GetWindowThreadProcessId(window, &mut pid);
            return vec![pid];
        }
        let mut child = Child { whose, pids: Vec::new() };
        EnumChildWindows(window, Some(each_child), &mut child as *mut Child as LPARAM);
        child.pids
    }

    unsafe extern "system" fn each_window(window: HWND, lparam: LPARAM) -> i32 {
        let search = &mut *(lparam as *mut Search);
        if IsWindowVisible(window) == 0 || !GetWindow(window, GW_OWNER).is_null() {
            return 1;
        }
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(window, DWMWA_CLOAKED as u32, (&mut cloaked as *mut u32).cast(), 4);
        // 2 is the shell's own cloak, which Xbox mode and hidden virtual desktops put on a window that is running
        // (`launch.rs`'s `may_be_the_games`), so it stays allowed; the App's suspension decides the rest (#352).
        if !matches!(cloaked, 0 | 2) {
            return 1;
        }
        let pids = owner_pids(window, search.whose);
        if pids.is_empty() {
            return 1;
        }
        // Only a window that is the App's costs a system snapshot, and only the first one does: no window, no
        // snapshot. Each window is judged on its own processes, so a parked one is skipped.
        let suspended = search.suspended.get_or_insert_with(suspended_pids);
        if !window_up(&pids, suspended) {
            return 1;
        }
        search.found.push(Found { window });
        // One look wants the highest window that is up, so nothing below it is asked of; Quit wants every one.
        if search.all {
            1
        } else {
            0
        }
    }

    /// Whether each process is suspended (every thread it has parked), by pid, from one snapshot of the system's
    /// processes. A process the snapshot does not report, or reports with no threads, is left out: `is_running`
    /// counts it awake.
    fn suspended_pids() -> HashMap<u32, bool> {
        let mut buffer: Vec<u64> = vec![0; 64 * 1024];
        let mut needed = 0u32;
        loop {
            let status = unsafe {
                NtQuerySystemInformation(
                    SystemProcessInformation,
                    buffer.as_mut_ptr().cast(),
                    (buffer.len() * std::mem::size_of::<u64>()) as u32,
                    &mut needed,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                if needed as usize <= buffer.len() * std::mem::size_of::<u64>() {
                    return HashMap::new();
                }
                buffer.resize(needed as usize / std::mem::size_of::<u64>() + 1, 0);
                continue;
            }
            if status.0 < 0 {
                return HashMap::new();
            }
            break;
        }
        let mut suspended = HashMap::new();
        let base = buffer.as_ptr().cast::<u8>();
        let mut offset = 0usize;
        loop {
            let entry = unsafe { &*(base.add(offset) as *const SYSTEM_PROCESS_INFORMATION) };
            let pid = entry.UniqueProcessId.0 as usize as u32;
            let threads = unsafe {
                base.add(offset + std::mem::size_of::<SYSTEM_PROCESS_INFORMATION>()) as *const SYSTEM_THREAD_INFORMATION
            };
            let threads: Vec<(u32, u32)> = (0..entry.NumberOfThreads as usize)
                .map(|i| unsafe {
                    let thread = &*threads.add(i);
                    (thread.ThreadState, thread.WaitReason)
                })
                .collect();
            if let Some(parked) = super::all_suspended(&threads) {
                suspended.insert(pid, parked);
            }
            if entry.NextEntryOffset == 0 {
                break;
            }
            offset += entry.NextEntryOffset as usize;
        }
        suspended
    }

    /// Whether a window is up: one of the App's own processes behind it is not suspended. So a window of only
    /// suspended processes is skipped, and a lower, awake window of the App still counts. A process the snapshot does
    /// not report, or reports with no threads, counts as awake.
    pub(super) fn window_up(pids: &[u32], suspended: &HashMap<u32, bool>) -> bool {
        let processes: Vec<Option<bool>> = pids.iter().map(|pid| suspended.get(pid).copied()).collect();
        super::is_running(true, &processes)
    }

    /// The App's windows that are up. Each candidate is judged on the App's own processes behind it against one
    /// snapshot of the system's processes, read only when the first candidate is found: no window, no snapshot. The
    /// highest window that is up, or every one for Quit.
    fn find(whose: &Whose, all: bool) -> Vec<Found> {
        let mut search = Search { whose, found: Vec::new(), all, suspended: None };
        unsafe { EnumWindows(Some(each_window), &mut search as *mut Search as LPARAM) };
        search.found
    }

    /// The App's window highest on the desktop, if one has shown and the App is not suspended.
    pub fn window_of(whose: &Whose) -> Option<HWND> {
        find(whose, false).into_iter().next().map(|found| found.window)
    }

    /// Every window of the App's that is up, while the App is not suspended.
    pub fn windows_of(whose: &Whose) -> Vec<HWND> {
        find(whose, true).into_iter().map(|found| found.window).collect()
    }

    /// Whether the App is running: a window is up and one of the App's own processes behind it is not suspended.
    pub fn running(whose: &Whose) -> bool {
        !find(whose, false).is_empty()
    }

    /// Puts the window in front: restored if it was minimised, then given the foreground. Whether it has it.
    pub unsafe fn bring_in_front(window: HWND) -> bool {
        if IsIconic(window) != 0 {
            ShowWindow(window, SW_RESTORE);
        }
        crate::take_foreground(window);
        GetForegroundWindow() == window
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::{App, AppKind};

    fn app(kind: AppKind, target: &str) -> App {
        App { id: 1, name: "An app".into(), kind, target: target.into(), icon: None, last_opened: 0 }
    }

    #[test]
    fn a_store_apps_windows_are_its_package_familys_whatever_the_program() {
        let whose = Whose::of(&app(AppKind::Store, "Microsoft.GamingApp_8wekyb3d8bbwe!Microsoft.Xbox.App"));
        assert_eq!(whose, Whose::Package("microsoft.gamingapp_8wekyb3d8bbwe".into()));
        assert!(whose.is("microsoft.gamingapp_8wekyb3d8bbwe", r"c:\program files\windowsapps\x\xboxpcapp.exe"));
        assert!(!whose.is("", r"c:\windows\system32\applicationframehost.exe"), "the frame's host is no package");
        assert!(!whose.is("microsoft.windowsstore_8wekyb3d8bbwe", ""));
    }

    #[test]
    fn a_programs_windows_are_those_of_its_path_however_it_was_typed() {
        let whose = Whose::of(&app(AppKind::Program, r#""C:/Tools/Thing.exe""#));
        assert_eq!(whose, Whose::Program(r"c:\tools\thing.exe".into()));
        assert!(whose.is("", r"c:\tools\thing.exe"));
        assert!(!whose.is("", r"c:\tools\other.exe"));
    }

    #[test]
    fn a_new_launch_cancels_a_pending_end() {
        let mut launches = Launches::default();
        let first = launches.started(1, vec![10]);
        assert_eq!(launches.pids_if(1, first), Some([10u32].as_slice()));
        let second = launches.started(1, vec![20]);
        assert_eq!(launches.pids_if(1, first), None, "starting it again cancels the pending end");
        assert_eq!(launches.pids_if(1, second), Some([20u32].as_slice()));
        assert_eq!(launches.generation(2), None, "an App the Dashboard never started");
    }

    #[test]
    fn a_quit_ends_only_what_the_dashboard_started_and_never_over_a_window() {
        let pids = [10u32, 11];
        assert_eq!(ending(false, Some(&pids)), Ending::End(&pids));
        assert_eq!(
            ending(true, Some(&pids)),
            Ending::Leave("still has a window after the close request: left running"),
            "a save-changes prompt or an App that will not close is left running"
        );
        assert_eq!(ending(false, None), Ending::Leave("it was started again: the pending end is cancelled"));
        assert_eq!(ending(false, Some(&[])), Ending::Leave("the Dashboard started no process of it: left running"));
    }

    #[test]
    fn a_process_is_suspended_only_when_every_thread_of_it_is_parked() {
        assert_eq!(all_suspended(&[(THREAD_WAITING, WAIT_REASON_SUSPENDED)]), Some(true));
        assert_eq!(
            all_suspended(&[(THREAD_WAITING, WAIT_REASON_SUSPENDED), (THREAD_WAITING, WAIT_REASON_SUSPENDED)]),
            Some(true),
            "every thread parked: the Store app Windows closed but did not end"
        );
        assert_eq!(
            all_suspended(&[(THREAD_WAITING, WAIT_REASON_SUSPENDED), (2, 0)]),
            Some(false),
            "one running thread is enough for the process to be awake"
        );
        assert_eq!(
            all_suspended(&[(THREAD_WAITING, 4)]),
            Some(false),
            "waiting for something other than a suspend is not parked"
        );
        assert_eq!(all_suspended(&[]), None, "no threads reported: not known, so the App is kept");
    }

    #[test]
    fn a_window_counts_as_running_only_while_a_process_behind_it_is_awake() {
        // A window the shell has cloaked (value 2, `each_window` keeps it) is a window like any other here.
        assert!(is_running(true, &[Some(false)]), "a shell-cloaked window of an awake process is running");
        assert!(!is_running(true, &[Some(true)]), "the same window of a fully suspended process is not");
        assert!(
            is_running(true, &[Some(true), Some(false)]),
            "one awake process behind the window is enough for it to be up"
        );
        assert!(is_running(true, &[None]), "a process missing from the snapshot is treated as awake");
        assert!(!is_running(false, &[Some(false)]), "no window at all: not running, whatever its processes do");
    }

    #[cfg(windows)]
    #[test]
    fn a_parked_window_above_an_awake_one_does_not_hide_the_app() {
        use win::window_up;
        let suspended = HashMap::from([(10u32, true), (20u32, false)]);
        assert!(!window_up(&[10], &suspended), "the parked window is skipped, whether one look or Quit asks");
        assert!(window_up(&[20], &suspended), "the awake window below it is the one found, so the App is running");
        assert!(
            window_up(&[10, 20], &suspended),
            "one awake process behind the window is enough for it to be up, and Quit collects only it"
        );
    }
}
