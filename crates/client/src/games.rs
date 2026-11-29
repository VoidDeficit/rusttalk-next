//! Noticing the game running on this computer, for the Connections card. Steam names
//! each game's folder after the game, so a running program from `steamapps/common`
//! names it without a list of games to keep up to date. When no Steam game runs, the
//! app in front counts if it fills the screen and is not one of the usual desktop apps.
//! Only that name is read; it leaves the computer only when the person shares their
//! card, like their bio.

use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often to look, on a thread of its own: listing processes can be slow.
const POLL: Duration = Duration::from_secs(10);

/// Whether this build can notice games at all.
pub const SUPPORTED: bool = cfg!(any(windows, target_os = "linux"));

/// What is running, kept where the window can read it without waiting.
pub struct Games {
    /// The game noticed running; `None` while none is.
    playing: Arc<Mutex<Option<String>>>,
    /// Dropping it ends the thread.
    _stop: Option<std::sync::mpsc::Sender<()>>,
}

impl Games {
    /// Start looking on a thread of its own; `None` where this build can't.
    pub fn start() -> Option<Self> {
        if cfg!(test) || !SUPPORTED {
            return None;
        }
        let playing = Arc::new(Mutex::new(None));
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let shared = playing.clone();
        let spawned = std::thread::Builder::new()
            .name("game-detect".into())
            .spawn(move || {
                loop {
                    let game = probe();
                    *shared.lock().unwrap_or_else(|e| e.into_inner()) = game;
                    if !matches!(
                        stopped.recv_timeout(POLL),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                    ) {
                        return;
                    }
                }
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "can't start noticing games");
            return None;
        }
        Some(Self {
            playing,
            _stop: Some(stop),
        })
    }

    /// The game noticed running, if any.
    pub fn playing(&self) -> Option<String> {
        (self.playing.lock().unwrap_or_else(|e| e.into_inner())).clone()
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn probe() -> Option<String> {
    // A library can have several games running (one left open in the background), so
    // the one in front wins, and the first found is only the fallback.
    let games: Vec<(String, String)> = (processes().into_iter())
        .filter_map(|path| {
            let game = rusttalk_core::connections::steam_game(&path)?;
            Some((path, game))
        })
        .collect();
    if games.is_empty() {
        return (front()).filter(|name| !desktop(name));
    }
    if let Some(foreground) = foreground_path()
        && let Some((_, game)) =
            (games.iter()).find(|(path, _)| path.eq_ignore_ascii_case(&foreground))
    {
        return Some(game.clone());
    }
    Some(games[0].1.clone())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn probe() -> Option<String> {
    None
}

/// Programs that fill the screen but are not games. The fallback would otherwise show
/// whatever the person happens to have in front of them, full screen.
#[cfg(any(windows, target_os = "linux"))]
const DESKTOP: [&str; 40] = [
    "applicationframehost",
    "battle.net",
    "brave",
    "chrome",
    "cmd",
    "code",
    "conhost",
    "discord",
    "eadesktop",
    "epicgameslauncher",
    "explorer",
    "firefox",
    "galaxyclient",
    "idea64",
    "mpc-hc64",
    "mpv",
    "msedge",
    "ms-teams",
    "notepad",
    "notepad++",
    "obs",
    "obs64",
    "opera",
    "outlook",
    "photoshop",
    "powerpnt",
    "powershell",
    "pwsh",
    "rider",
    "rusttalk",
    "signal",
    "slack",
    "spotify",
    "steam",
    "steamwebhelper",
    "teams",
    "telegram",
    "vlc",
    "wezterm",
    "zoom",
];

/// Whether `name` is one of the usual desktop apps rather than a game.
#[cfg(any(windows, target_os = "linux"))]
fn desktop(name: &str) -> bool {
    (DESKTOP.iter()).any(|app| app.eq_ignore_ascii_case(name))
}

/// The executable's own name, without its folder or `.exe`.
#[cfg(windows)]
fn label(path: &str) -> Option<String> {
    let name = std::path::Path::new(path)
        .file_stem()?
        .to_string_lossy()
        .into_owned();
    let name = rusttalk_core::connections::clean_playing(&name);
    (!name.is_empty() && !desktop(&name)).then_some(name)
}

#[cfg(windows)]
fn processes() -> Vec<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::ProcessStatus::EnumProcesses;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::core::PWSTR;

    /// Room for more processes than a desktop normally has; the rest are missed.
    const MOST: usize = 4096;

    let mut pids = [0u32; MOST];
    let mut used = 0u32;
    // SAFETY: `pids` holds MOST u32s and `used` its size in bytes, as the call needs.
    if unsafe {
        EnumProcesses(
            pids.as_mut_ptr(),
            (MOST * size_of::<u32>()) as u32,
            &mut used,
        )
    }
    .is_err()
    {
        return Vec::new();
    }
    let count = (used as usize / size_of::<u32>()).min(MOST);
    (pids[..count])
        .iter()
        .filter_map(|pid| {
            // A process opened for reading only; system processes refuse and are skipped.
            let handle =
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, *pid) }.ok()?;
            let mut path = [0u16; 1024];
            let mut length = path.len() as u32;
            // SAFETY: `handle` is ours, and `path` holds length u16s.
            let read = unsafe {
                QueryFullProcessImageNameW(
                    handle,
                    PROCESS_NAME_WIN32,
                    PWSTR(path.as_mut_ptr()),
                    &mut length,
                )
            };
            // SAFETY: the handle came from OpenProcess and is closed once here.
            let _ = unsafe { CloseHandle(handle) };
            read.ok()?;
            Some(String::from_utf16_lossy(&path[..length as usize]))
        })
        .collect()
}

/// The program whose window is in front, if there is one.
#[cfg(windows)]
fn foreground_path() -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    use windows::core::PWSTR;

    // SAFETY: every call here only reads the window and the process it names.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut path = [0u16; 1024];
        let mut length = path.len() as u32;
        let read = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        );
        // SAFETY: the handle came from OpenProcess and is closed once here.
        let _ = CloseHandle(handle);
        read.ok()?;
        Some(String::from_utf16_lossy(&path[..length as usize]))
    }
}

/// Which window fills a screen differs per compositor, so Linux names Steam games only.
#[cfg(target_os = "linux")]
fn foreground_path() -> Option<String> {
    None
}

/// The app whose window fills a screen, if one does.
#[cfg(windows)]
fn front() -> Option<String> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect};

    // SAFETY: these calls only read the window's size and the monitor it is on.
    let full = unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() {
            return None;
        }
        let mut area = RECT::default();
        GetWindowRect(window, &mut area).ok()?;
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let screen = info.rcMonitor;
        area.left <= screen.left
            && area.top <= screen.top
            && area.right >= screen.right
            && area.bottom >= screen.bottom
    };
    if !full {
        return None;
    }
    label(&foreground_path()?)
}

#[cfg(target_os = "linux")]
fn processes() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    (entries.flatten())
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            !name.is_empty() && name.chars().all(|c| c.is_ascii_digit())
        })
        .filter_map(|entry| std::fs::read_link(entry.path().join("exe")).ok())
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

/// Which window fills a screen differs per compositor, so Linux names Steam games only.
#[cfg(target_os = "linux")]
fn front() -> Option<String> {
    None
}
