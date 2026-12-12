use std::path::{Path, PathBuf};

#[cfg(windows)]
static INSTANCE_MUTEX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static INSTANCE_LOCK: std::sync::OnceLock<MacInstanceLock> = std::sync::OnceLock::new();

fn pidfile() -> PathBuf {
    crate::store::app_data_dir().join("cap-gpui.pid")
}

pub fn acquire() {
    let path = pidfile();
    #[cfg(target_os = "macos")]
    {
        let lock = match acquire_macos_instance(&path, activate_macos_instance) {
            Ok(Some(lock)) => lock,
            Ok(None) => crate::startup::exit(0),
            Err(error) => {
                crate::startup::fail(format!("Could not acquire the Cap instance lock: {error}"))
            }
        };
        if INSTANCE_LOCK.set(lock).is_err() {
            crate::startup::fail("The Cap instance lock was initialized twice.");
        }
        if let Err(error) = publish_macos_pidfile(&path) {
            crate::startup::fail(format!(
                "Could not publish the Cap instance pidfile: {error}"
            ));
        }
    }
    #[cfg(windows)]
    let _launch_lock = acquire_windows_instance(&path);
    #[cfg(target_os = "linux")]
    let _launch_lock = match acquire_linux_instance(&path) {
        Ok(LinuxLaunch::HandedOff) => crate::startup::exit(0),
        Ok(LinuxLaunch::Start(lock)) => lock,
        Err(error) => crate::startup::fail(error),
    };
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        if let Err(error) = std::fs::write(&path, std::process::id().to_string()) {
            tracing::warn!(%error, "could not write the instance pidfile");
        }
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
enum LinuxLaunch {
    HandedOff,
    /// Held until this launch has published its pidfile, so the next launch
    /// finds it instead of a stale pid.
    Start(std::fs::File),
}

/// Launches of one profile take turns through an exclusive lock, so two of
/// them can never both start.
#[cfg(target_os = "linux")]
fn acquire_linux_instance(path: &Path) -> Result<LinuxLaunch, String> {
    let lock = lock_linux_launch(path)
        .map_err(|error| format!("Could not acquire the Cap instance lock: {error}"))?;
    match running_linux_instance(path) {
        Some(pid) => {
            tracing::info!(pid, "Cap GPUI is already running");
            Ok(LinuxLaunch::HandedOff)
        }
        None => Ok(LinuxLaunch::Start(lock)),
    }
}

#[cfg(target_os = "linux")]
fn running_linux_instance(path: &Path) -> Option<u32> {
    let pid = std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<i32>()
        .ok()?;
    (pid > 0 && pid != std::process::id() as i32 && is_cap_gpui(pid)).then_some(pid as u32)
}

#[cfg(target_os = "linux")]
fn lock_linux_launch(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.with_extension("lock"))?;
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(file);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Linux zombies retain their comm name but lose their exe link.
#[cfg(unix)]
fn is_cap_gpui(pid: i32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|path| is_cap_gpui_image(&path))
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;

        let mut buffer = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let length =
            unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
        length > 0
            && buffer
                .split(|byte| *byte == 0)
                .next()
                .is_some_and(|path| is_cap_gpui_image(Path::new(std::ffi::OsStr::from_bytes(path))))
    }
}

fn is_cap_gpui_image(path: &Path) -> bool {
    #[cfg(windows)]
    const IMAGE_NAMES: [&str; 3] = ["Vexil.exe", "Cap.exe", "cap-gpui.exe"];
    #[cfg(not(windows))]
    const IMAGE_NAMES: [&str; 3] = ["Vexil", "Cap", "cap-gpui"];

    let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str) else {
        return false;
    };
    #[cfg(target_os = "linux")]
    let name = name.strip_suffix(" (deleted)").unwrap_or(name);
    IMAGE_NAMES
        .iter()
        .any(|image| name.eq_ignore_ascii_case(image))
}

#[cfg(target_os = "macos")]
struct MacInstanceLock {
    file: std::fs::File,
    owner_pid: libc::pid_t,
}

#[cfg(target_os = "macos")]
impl MacInstanceLock {
    fn acquire(path: &Path) -> std::io::Result<Option<Self>> {
        use std::os::{
            fd::AsRawFd,
            unix::fs::{MetadataExt, OpenOptionsExt},
        };

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err(std::io::Error::other(
                "The Cap GPUI instance lock is not a private file",
            ));
        }
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error();
            return if error.kind() == std::io::ErrorKind::WouldBlock {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let current = path.symlink_metadata()?;
        if !current.is_file() || current.dev() != metadata.dev() || current.ino() != metadata.ino()
        {
            return Err(std::io::Error::other("The Cap GPUI instance lock changed"));
        }
        Ok(Some(Self {
            file,
            owner_pid: unsafe { libc::getpid() },
        }))
    }
}

#[cfg(target_os = "macos")]
impl Drop for MacInstanceLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;

        // A fork child must not unlock its parent's shared file description.
        if self.owner_pid == unsafe { libc::getpid() }
            && unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) } != 0
        {
            tracing::warn!(error = %std::io::Error::last_os_error(), "Could not release the Cap GPUI instance lock");
        }
    }
}

#[cfg(target_os = "macos")]
fn read_macos_instance_file(path: &Path) -> std::io::Result<String> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > 128 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Invalid Cap GPUI instance metadata",
        ));
    }
    let mut bytes = Vec::new();
    file.take(129).read_to_end(&mut bytes)?;
    if bytes.len() > 128 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Cap GPUI instance metadata changed",
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Invalid Cap GPUI instance metadata encoding",
        )
    })
}

#[cfg(target_os = "macos")]
fn macos_instance_pid(path: &Path) -> std::io::Result<Option<u32>> {
    let raw = match read_macos_instance_file(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(raw
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|pid| *pid > 0 && *pid != std::process::id() as i32 && is_cap_gpui(*pid))
        .map(|pid| pid as u32))
}

#[cfg(target_os = "macos")]
fn acquire_macos_instance(
    path: &Path,
    activate: impl FnOnce(u32),
) -> std::io::Result<Option<MacInstanceLock>> {
    let lock = MacInstanceLock::acquire(&path.with_extension("lock"))?;
    let mut incumbent = macos_instance_pid(path)?;
    if lock.is_none() {
        for _ in 0..40 {
            if incumbent.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            incumbent = macos_instance_pid(path)?;
        }
    }
    if let Some(pid) = incumbent {
        activate(pid);
        return Ok(None);
    }
    if lock.is_none() {
        tracing::warn!("Cap GPUI is still starting; the existing instance remains unchanged");
    }
    Ok(lock)
}

#[cfg(target_os = "macos")]
fn publish_macos_pidfile(path: &Path) -> std::io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};

    let temporary_path = path.with_extension(format!("pid.{}.tmp", crate::store::new_uuid_v4()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary_path)?;
    let result = write!(file, "{}", std::process::id())
        .and_then(|()| std::fs::rename(&temporary_path, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary_path);
    }
    result
}

#[cfg(target_os = "macos")]
fn activate_macos_instance(pid: u32) {
    use objc2::{class, msg_send, runtime::AnyObject};

    unsafe {
        let instance: *mut AnyObject = msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid as i32];
        if !instance.is_null() {
            let _: bool = msg_send![instance, activateWithOptions: 1_usize << 1];
        }
    }
}

/// Held until this launch has published its pidfile, so the next launch finds
/// it instead of a stale pid.
#[cfg(windows)]
fn acquire_windows_instance(path: &Path) -> WindowsLaunchLock {
    use std::hash::{Hash, Hasher};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::CreateMutexW,
    };

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    let profile = format!("{:016x}", hasher.finish());
    let launch_lock = match lock_windows_launch(&format!("Local\\CapGpuiLaunch-{profile}")) {
        Ok(lock) => lock,
        Err(error) => {
            crate::startup::fail(format!("Could not acquire the Cap instance lock: {error}"))
        }
    };
    let name = format!("Local\\CapGpui-{profile}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();

    let mut confirmed = None;
    let mut ended = None;
    let mutex = loop {
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        let last_error = unsafe { GetLastError() };
        if mutex.is_null() {
            crate::startup::fail(format!(
                "Could not create the Cap instance mutex (Windows error {last_error})."
            ));
        }
        if last_error != ERROR_ALREADY_EXISTS {
            break mutex;
        }

        let handed_off = hand_off_to_windows_instance(path);
        let _ = unsafe { CloseHandle(mutex) };
        let pid = match handed_off {
            Ok(()) => crate::startup::exit(0),
            Err(Some(pid)) => pid,
            Err(None) => crate::startup::fail(
                "Another copy of Cap is running but could not be reached. End Cap in Task Manager, then open it again.",
            ),
        };
        match takeover_step(pid, confirmed, ended) {
            TakeoverStep::Ask => {
                tracing::warn!(pid, "the running Cap GPUI is not responding");
                if !crate::startup::confirm_quit_unresponsive() {
                    crate::startup::exit(0);
                }
                confirmed = Some(pid);
            }
            TakeoverStep::End => {
                match end_windows_process(pid) {
                    Ok(()) => tracing::info!(pid, "ended the unresponsive Cap GPUI"),
                    Err(error) => {
                        tracing::warn!(pid, %error, "could not end the unresponsive Cap GPUI")
                    }
                }
                ended = Some(pid);
            }
            TakeoverStep::GiveUp => crate::startup::fail(format!(
                "The copy of Cap that isn't responding (process {pid}) could not be quit. Restart your computer, then open Cap again."
            )),
        }
    };

    if INSTANCE_MUTEX.set(mutex as usize).is_err() {
        let _ = unsafe { CloseHandle(mutex) };
        crate::startup::fail("The Cap instance mutex was initialized twice.");
    }
    launch_lock
}

/// Launches of one profile take turns through this lock, and only the holder
/// opens the instance mutex. A launch still checking on a frozen copy would
/// otherwise keep that mutex alive after another launch ended the copy, so
/// both would find it taken with nobody behind it and stop. A launch that
/// dies while holding the lock leaves it abandoned, which counts as free.
#[cfg(windows)]
struct WindowsLaunchLock(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for WindowsLaunchLock {
    fn drop(&mut self) {
        use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::ReleaseMutex};

        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
fn lock_windows_launch(name: &str) -> std::io::Result<WindowsLaunchLock> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0},
        System::Threading::{CreateMutexW, INFINITE, WaitForSingleObject},
    };

    let name = name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if mutex.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    match unsafe { WaitForSingleObject(mutex, INFINITE) } {
        WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(WindowsLaunchLock(mutex)),
        _ => {
            let error = std::io::Error::last_os_error();
            let _ = unsafe { CloseHandle(mutex) };
            Err(error)
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
enum TakeoverStep {
    Ask,
    End,
    GiveUp,
}

/// Every pass re-takes the lock and repeats the hand-off, so a copy that
/// recovered or exited while the prompt was open is never ended, and only the
/// exact process the user confirmed is.
#[cfg(any(windows, test))]
fn takeover_step(pid: u32, confirmed: Option<u32>, ended: Option<u32>) -> TakeoverStep {
    if ended == Some(pid) {
        TakeoverStep::GiveUp
    } else if confirmed == Some(pid) {
        TakeoverStep::End
    } else {
        TakeoverStep::Ask
    }
}

/// How long a window may go without handling messages before it counts as
/// frozen: the same five seconds after which Windows itself marks a window
/// "Not Responding".
#[cfg(windows)]
const WINDOW_RESPONSE_TIMEOUT_MS: u32 = 5000;

/// `Err` carries the running instance's pid when one was identified. Only a
/// window that answers messages is brought forward: activating a frozen one
/// shows nothing, and the new launch would exit without a trace.
#[cfg(windows)]
fn hand_off_to_windows_instance(path: &Path) -> Result<(), Option<u32>> {
    let mut identified = None;
    for _ in 0..40 {
        identified = windows_instance_pid(path);
        if identified.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let Some(pid) = identified else {
        return Err(None);
    };
    tracing::info!(pid, "Cap GPUI is already running; bringing it forward");
    match windows_instance_window(pid) {
        Some(window) if windows_window_responds(window) => {
            activate_windows_window(window);
            Ok(())
        }
        _ => Err(Some(pid)),
    }
}

#[cfg(windows)]
fn windows_window_responds(window: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NULL,
    };

    let mut result = 0;
    unsafe {
        SendMessageTimeoutW(
            window,
            WM_NULL,
            0,
            0,
            SMTO_ABORTIFHUNG,
            WINDOW_RESPONSE_TIMEOUT_MS,
            &mut result,
        ) != 0
    }
}

#[cfg(windows)]
fn end_windows_process(pid: u32) -> std::io::Result<()> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{
            OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess,
            WaitForSingleObject,
        },
    };

    let process = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) };
    if process.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    if !windows_process_is_cap(pid) {
        let _ = unsafe { CloseHandle(process) };
        return Ok(());
    }
    let result = if unsafe { TerminateProcess(process, 1) } == 0 {
        Err(std::io::Error::last_os_error())
    } else if unsafe { WaitForSingleObject(process, 5000) } != WAIT_OBJECT_0 {
        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the process did not exit after being ended",
        ))
    } else {
        Ok(())
    };
    let _ = unsafe { CloseHandle(process) };
    result
}

/// The pidfile lives in this profile's app-data folder, the one the instance
/// mutex is named after, so it cannot name a Cap running for another profile.
#[cfg(windows)]
fn windows_instance_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|contents| contents.trim().parse().ok())
        .filter(|pid| windows_process_is_cap(*pid))
}

#[cfg(windows)]
fn windows_process_is_cap(pid: u32) -> bool {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
    };

    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return false;
    }

    let mut image = [0_u16; 1024];
    let mut len = image.len() as u32;
    let found =
        unsafe { QueryFullProcessImageNameW(process, 0, image.as_mut_ptr(), &mut len) } != 0;
    let _ = unsafe { CloseHandle(process) };
    found
        && is_cap_gpui_image(&PathBuf::from(std::ffi::OsString::from_wide(
            &image[..len as usize],
        )))
}

#[cfg(windows)]
fn activate_windows_window(window: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SW_RESTORE, SetForegroundWindow, ShowWindow,
    };

    unsafe {
        ShowWindow(window, SW_RESTORE);
        SetForegroundWindow(window);
    }
}

#[cfg(windows)]
fn windows_instance_window(pid: u32) -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::{
        Foundation::{BOOL, HWND, LPARAM, TRUE},
        UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible},
    };

    struct Activation {
        pid: u32,
        visible: Option<HWND>,
        fallback: Option<HWND>,
    }

    unsafe extern "system" fn find_window(window: HWND, data: LPARAM) -> BOOL {
        let activation = unsafe { &mut *(data as *mut Activation) };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(window, &mut owner) };
        if owner == activation.pid {
            if activation.fallback.is_none() {
                activation.fallback = Some(window);
            }
            if activation.visible.is_none() && unsafe { IsWindowVisible(window) } != 0 {
                activation.visible = Some(window);
            }
        }
        TRUE
    }

    let mut activation = Activation {
        pid,
        visible: None,
        fallback: None,
    };
    unsafe {
        EnumWindows(
            Some(find_window),
            std::ptr::addr_of_mut!(activation) as isize,
        );
    }

    activation.visible.or(activation.fallback)
}

#[cfg(test)]
mod tests {
    use super::is_cap_gpui_image;
    use std::path::Path;

    #[test]
    fn gpui_process_image_must_match_exactly() {
        #[cfg(windows)]
        let names = ["cap-gpui.exe", "Cap.exe"];
        #[cfg(not(windows))]
        let names = ["cap-gpui", "Cap"];

        for name in names {
            assert!(is_cap_gpui_image(Path::new(name)));
            assert!(is_cap_gpui_image(Path::new(&name.to_ascii_uppercase())));
        }
        assert!(!is_cap_gpui_image(Path::new("not-cap-gpui")));
        assert!(!is_cap_gpui_image(Path::new("cap-gpui-helper")));
        assert!(!is_cap_gpui_image(Path::new("Cap Helper")));
        assert!(!is_cap_gpui_image(Path::new("cap-cli")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_process_check_distinguishes_live_unlinked_and_exited_processes() {
        let directory = std::env::temp_dir().join(format!(
            "cap-gpui-process-test-{}",
            crate::store::new_uuid_v4()
        ));
        std::fs::create_dir(&directory).unwrap();
        let binary = directory.join("cap-gpui");
        std::fs::copy("/bin/sleep", &binary).unwrap();
        let mut child = spawn_copied_sleep(&binary);
        let pid = child.id() as i32;
        let started = std::time::Instant::now();
        // spawn can return before /proc stops exposing the child's pre-exec image.
        while !std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|path| path == binary)
            && started.elapsed() < std::time::Duration::from_secs(5)
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let live = super::is_cap_gpui(pid);
        std::fs::remove_file(&binary).unwrap();
        let unlinked = super::is_cap_gpui(pid);
        child.kill().unwrap();
        let started = std::time::Instant::now();
        let mut zombie = false;
        while started.elapsed() < std::time::Duration::from_secs(5) {
            zombie = std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
                stat.rsplit_once(") ")
                    .is_some_and(|(_, state)| state.starts_with('Z'))
            });
            if zombie {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let exited = super::is_cap_gpui(pid);
        child.wait().unwrap();
        std::fs::remove_dir(directory).unwrap();

        assert!(live);
        assert!(unlinked);
        assert!(zombie);
        assert!(!exited);
        assert!(!super::is_cap_gpui(pid));
        assert!(!super::is_cap_gpui(std::process::id() as i32));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_acquire_child_probe() {
        if std::env::var_os("CAP_GPUI_ACQUIRE_CHILD_PROBE").is_none() {
            return;
        }
        super::acquire();
        let marker = crate::store::app_data_dir().join("acquire-returned");
        std::fs::write(marker, std::process::id().to_string()).unwrap();
    }

    /// Runs a fresh copy of `/bin/sleep` for 30 s. A test thread that forks
    /// while the copy's write descriptor is open holds it until its exec, and
    /// exec of the copy fails with ETXTBSY until then.
    #[cfg(target_os = "linux")]
    fn spawn_copied_sleep(binary: &Path) -> std::process::Child {
        let started = std::time::Instant::now();
        loop {
            match std::process::Command::new(binary).arg("30").spawn() {
                Err(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                        && started.elapsed() < std::time::Duration::from_secs(5) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                result => break result.unwrap(),
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) struct LinuxAcquireFixture {
        directory: std::path::PathBuf,
        pub(super) children: Vec<std::process::Child>,
    }

    #[cfg(target_os = "linux")]
    impl LinuxAcquireFixture {
        pub(super) fn new() -> Self {
            let directory = std::env::temp_dir().join(format!(
                "cap-gpui-acquire-test-{}",
                crate::store::new_uuid_v4()
            ));
            std::fs::create_dir(&directory).unwrap();
            Self {
                directory,
                children: Vec::new(),
            }
        }

        pub(super) fn start_incumbent(&mut self) -> u32 {
            let binary = self.directory.join("cap-gpui");
            std::fs::copy("/bin/sleep", &binary).unwrap();
            let child = spawn_copied_sleep(&binary);
            let pid = child.id();
            self.children.push(child);
            let started = std::time::Instant::now();
            while !std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|path| path == binary) {
                assert!(started.elapsed() < std::time::Duration::from_secs(5));
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            pid
        }

        fn launch_again(&mut self) -> u32 {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "single_instance::tests::linux_acquire_child_probe",
                    "--test-threads=1",
                ])
                .env("CAP_GPUI_ACQUIRE_CHILD_PROBE", "1")
                .env("CAP_GPUI_APP_DATA_DIR", &self.directory)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let pid = child.id();
            self.children.push(child);
            let child = self.children.last_mut().unwrap();
            let started = std::time::Instant::now();
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    assert!(status.success());
                    return pid;
                }
                assert!(started.elapsed() < std::time::Duration::from_secs(5));
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for LinuxAcquireFixture {
        fn drop(&mut self) {
            for child in &mut self.children {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_initial_launch_owns_only_its_pidfile() {
        let mut fixture = LinuxAcquireFixture::new();
        let launched = fixture.launch_again().to_string();
        assert_eq!(
            std::fs::read_to_string(fixture.directory.join("cap-gpui.pid")).unwrap(),
            launched,
        );
        assert_eq!(
            std::fs::read_to_string(fixture.directory.join("acquire-returned")).unwrap(),
            launched,
        );
        let mut entries = std::fs::read_dir(&fixture.directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        entries.sort();
        // The launch lock stays on disk: removing it would let two launches
        // lock different files and both carry on.
        assert_eq!(
            entries,
            ["acquire-returned", "cap-gpui.lock", "cap-gpui.pid"]
        );
        let lock = std::fs::metadata(fixture.directory.join("cap-gpui.lock")).unwrap();
        assert_eq!(lock.len(), 0);
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&lock.permissions()) & 0o777,
            0o600
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_relaunch_preserves_live_and_unlinked_incumbent_pidfile() {
        use std::os::unix::fs::MetadataExt;

        let mut fixture = LinuxAcquireFixture::new();
        let incumbent = fixture.start_incumbent();
        let pidfile = fixture.directory.join("cap-gpui.pid");
        let original = incumbent.to_string();
        std::fs::write(&pidfile, &original).unwrap();
        let before = std::fs::metadata(&pidfile).unwrap();
        for unlinked in [false, true] {
            if unlinked {
                std::fs::remove_file(fixture.directory.join("cap-gpui")).unwrap();
            }
            fixture.launch_again();
            assert!(fixture.children[0].try_wait().unwrap().is_none());
            assert_eq!(std::fs::read_to_string(&pidfile).unwrap(), original);
            let after = std::fs::metadata(&pidfile).unwrap();
            assert_eq!(after.ino(), before.ino());
            assert_eq!(after.mtime(), before.mtime());
            assert_eq!(after.mtime_nsec(), before.mtime_nsec());
            assert_eq!(after.ctime(), before.ctime());
            assert_eq!(after.ctime_nsec(), before.ctime_nsec());
            assert!(!fixture.directory.join("acquire-returned").exists());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_relaunch_after_dead_or_stale_owner_starts_normally() {
        let mut fixture = LinuxAcquireFixture::new();
        let incumbent = fixture.start_incumbent();
        fixture.children[0].kill().unwrap();
        fixture.children[0].wait().unwrap();
        let pidfile = fixture.directory.join("cap-gpui.pid");
        for stale in [
            incumbent.to_string(),
            "not-a-pid".to_string(),
            "0".to_string(),
        ] {
            std::fs::write(&pidfile, stale).unwrap();
            let launched = fixture.launch_again().to_string();
            assert_eq!(std::fs::read_to_string(&pidfile).unwrap(), launched);
            assert_eq!(
                std::fs::read_to_string(fixture.directory.join("acquire-returned")).unwrap(),
                launched
            );
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::*;
    use std::os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink},
    };

    struct Fixture {
        directory: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!(
                "cap-gpui-macos-instance-{}",
                crate::store::new_uuid_v4()
            ));
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .unwrap();
            Self { directory }
        }

        fn pidfile(&self) -> PathBuf {
            self.directory.join("cap-gpui.pid")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    fn identity(path: &Path) -> (u64, u64, Vec<u8>) {
        let metadata = path.symlink_metadata().unwrap();
        (metadata.dev(), metadata.ino(), std::fs::read(path).unwrap())
    }

    #[test]
    fn lock_is_private_exclusive_and_released_without_removing_metadata() {
        let fixture = Fixture::new();
        let path = fixture.pidfile().with_extension("lock");
        let first = MacInstanceLock::acquire(&path).unwrap().unwrap();
        assert_eq!(
            first.file.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        let flags = unsafe { libc::fcntl(first.file.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0);
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
        assert!(MacInstanceLock::acquire(&path).unwrap().is_none());
        std::fs::write(fixture.pidfile(), "owner-pid").unwrap();
        let before = identity(&path);
        let pid_before = identity(&fixture.pidfile());
        let inherited = first.file.try_clone().unwrap();
        drop(first);
        let second = MacInstanceLock::acquire(&path).unwrap().unwrap();
        drop(inherited);
        assert!(MacInstanceLock::acquire(&path).unwrap().is_none());
        drop(second);
        assert_eq!(identity(&path), before);
        assert_eq!(identity(&fixture.pidfile()), pid_before);
    }

    #[test]
    fn lock_rejects_symlinks_and_hardlinks_without_touching_target() {
        let fixture = Fixture::new();
        let target = fixture.directory.join("protected");
        std::fs::write(&target, "unchanged").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        let before = identity(&target);
        let path = fixture.pidfile().with_extension("lock");
        symlink(&target, &path).unwrap();
        assert!(MacInstanceLock::acquire(&path).is_err());
        assert_eq!(identity(&target), before);
        std::fs::remove_file(&path).unwrap();
        std::fs::hard_link(&target, &path).unwrap();
        assert!(MacInstanceLock::acquire(&path).is_err());
        assert_eq!(identity(&target), before);
    }
}

#[cfg(all(test, windows))]
mod windows_takeover_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A stand-in for a running Cap: `ping.exe` copied to `Cap.exe`, so its
    /// image name is Cap's while it runs headless for as long as a test needs.
    struct FakeCap {
        directory: tempfile::TempDir,
        child: std::process::Child,
    }

    impl FakeCap {
        fn start() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let system = std::env::var_os("SystemRoot").unwrap();
            let image = directory.path().join("Cap.exe");
            std::fs::copy(
                PathBuf::from(system).join("System32").join("PING.EXE"),
                &image,
            )
            .unwrap();
            let child = std::process::Command::new(&image)
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            Self { directory, child }
        }

        fn pid(&self) -> u32 {
            self.child.id()
        }

        fn pidfile(&self) -> PathBuf {
            let path = self.directory.path().join("cap-gpui.pid");
            std::fs::write(&path, self.pid().to_string()).unwrap();
            path
        }
    }

    impl Drop for FakeCap {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn exited(child: &mut std::process::Child) -> bool {
        child.try_wait().unwrap().is_some()
    }

    #[test]
    fn a_pidfile_naming_a_process_that_is_not_cap_identifies_no_instance() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cap-gpui.pid");
        std::fs::write(&path, std::process::id().to_string()).unwrap();
        assert_eq!(windows_instance_pid(&path), None);

        let mut gone = std::process::Command::new("cmd")
            .args(["/C", "exit"])
            .spawn()
            .unwrap();
        let gone_pid = gone.id();
        gone.wait().unwrap();
        std::fs::write(&path, gone_pid.to_string()).unwrap();
        assert_eq!(windows_instance_pid(&path), None);

        std::fs::write(&path, "not a pid").unwrap();
        assert_eq!(windows_instance_pid(&path), None);
    }

    #[test]
    fn a_held_lock_with_no_identifiable_instance_is_reported() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cap-gpui.pid");
        std::fs::write(&path, std::process::id().to_string()).unwrap();
        let started = Instant::now();
        assert_eq!(hand_off_to_windows_instance(&path), Err(None));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn an_instance_without_a_window_is_reported() {
        let fake = FakeCap::start();
        let path = fake.pidfile();
        assert_eq!(hand_off_to_windows_instance(&path), Err(Some(fake.pid())));
    }

    #[test]
    fn ending_an_unresponsive_instance_waits_for_it_to_exit() {
        let mut fake = FakeCap::start();
        assert!(windows_process_is_cap(fake.pid()));
        end_windows_process(fake.pid()).unwrap();
        assert!(exited(&mut fake.child));
        assert!(!windows_process_is_cap(fake.pid()));
    }

    fn launch_lock_name() -> String {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        format!(
            "Local\\CapGpuiLaunchTest-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        )
    }

    #[test]
    fn a_second_launch_waits_until_the_first_releases_the_lock() {
        let name = launch_lock_name();
        let first = lock_windows_launch(&name).unwrap();
        let (acquired, waiting) = std::sync::mpsc::channel();
        let second = std::thread::spawn({
            let name = name.clone();
            move || {
                let lock = lock_windows_launch(&name).unwrap();
                acquired.send(()).unwrap();
                drop(lock);
            }
        });
        assert!(waiting.recv_timeout(Duration::from_millis(300)).is_err());
        drop(first);
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        second.join().unwrap();
    }

    #[test]
    fn a_launch_that_died_holding_the_lock_does_not_block_the_next() {
        let name = launch_lock_name();
        std::thread::spawn({
            let name = name.clone();
            move || std::mem::forget(lock_windows_launch(&name).unwrap())
        })
        .join()
        .unwrap();
        let (acquired, waiting) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let lock = lock_windows_launch(&name).unwrap();
            acquired.send(()).unwrap();
            drop(lock);
        });
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn a_launch_of_another_profile_never_waits() {
        let held = lock_windows_launch(&launch_lock_name()).unwrap();
        let other = launch_lock_name();
        let (acquired, waiting) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let lock = lock_windows_launch(&other).unwrap();
            acquired.send(()).unwrap();
            drop(lock);
        });
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(held);
    }

    #[test]
    fn ending_never_touches_a_process_that_is_not_cap() {
        let mut other = std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        end_windows_process(other.id()).unwrap();
        assert!(!exited(&mut other));
        other.kill().unwrap();
        other.wait().unwrap();
    }
}

#[cfg(test)]
mod takeover_step_tests {
    use super::*;

    #[test]
    fn only_the_confirmed_process_is_ended_and_only_once() {
        assert_eq!(takeover_step(7, None, None), TakeoverStep::Ask);
        assert_eq!(takeover_step(7, Some(7), None), TakeoverStep::End);
        assert_eq!(takeover_step(8, Some(7), None), TakeoverStep::Ask);
        assert_eq!(takeover_step(7, Some(7), Some(7)), TakeoverStep::GiveUp);
        assert_eq!(takeover_step(8, Some(8), Some(7)), TakeoverStep::End);
    }
}
