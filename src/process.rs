use std::{
    fs, io,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::Path,
    process::Command,
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE, STILL_ACTIVE},
    System::{
        Console::{
            AttachConsole, CTRL_C_EVENT, FreeConsole, GenerateConsoleCtrlEvent,
            GetConsoleProcessList, SetConsoleCtrlHandler,
        },
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            CREATE_NEW_CONSOLE, CREATE_NO_WINDOW, CreateProcessW, GetExitCodeProcess,
            GetProcessTimes, OpenProcess, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW, STARTF_USESHOWWINDOW, STARTUPINFOW,
        },
    },
};

pub fn server_process(pid: u32, executable: &Path) -> bool {
    server_started_at(pid, executable).is_some()
}

pub fn server_started_at(pid: u32, executable: &Path) -> Option<u64> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut exit_code = 0;
    let mut image = vec![0u16; 32768];
    let mut len = image.len() as u32;
    let mut created = FILETIME::default();
    let (mut exited, mut kernel, mut user) = (created, created, created);
    let ok = unsafe {
        let result = GetExitCodeProcess(handle, &mut exit_code) != 0
            && exit_code == STILL_ACTIVE as u32
            && QueryFullProcessImageNameW(handle, 0, image.as_mut_ptr(), &mut len) != 0
            && GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) != 0;
        CloseHandle(handle);
        result
    };
    (ok && comparable(Path::new(&String::from_utf16_lossy(&image[..len as usize])))
        == comparable(executable))
    .then_some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

fn comparable(path: &Path) -> String {
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    path.to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_lowercase()
}

pub fn external_server(executable: &Path) -> io::Result<bool> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut found = false;
    let mut available = unsafe { Process32FirstW(snapshot, &mut entry) };
    while available != 0 {
        let end = entry
            .szExeFile
            .iter()
            .position(|&ch| ch == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
        if name.eq_ignore_ascii_case("VRisingServer.exe")
            && server_process(entry.th32ProcessID, executable)
        {
            found = true;
            break;
        }
        available = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    unsafe {
        CloseHandle(snapshot);
    }
    Ok(found)
}

pub fn start(executable: &Path, data: &Path, log: &Path, items: Option<&Path>) -> io::Result<u32> {
    let mut arguments = vec![
        executable.as_os_str(),
        "-batchmode".as_ref(),
        "-nographics".as_ref(),
        "-persistentDataPath".as_ref(),
        data.as_os_str(),
        "-logFile".as_ref(),
        log.as_os_str(),
    ];
    if let Some(items) = items {
        arguments.extend(["-vrmanagerItems".as_ref(), items.as_os_str()]);
    }
    let mut command = Vec::new();
    for argument in arguments {
        if !command.is_empty() {
            command.push(b' ' as u16);
        }
        let quoted: Vec<u16> = argument.encode_wide().collect();
        if quoted.contains(&0) || quoted.contains(&(b'"' as u16)) {
            return Err(io::Error::other(
                "La ruta del servidor contiene caracteres inválidos.",
            ));
        }
        command.push(b'"' as u16);
        command.extend_from_slice(&quoted);
        command.extend(
            quoted
                .iter()
                .rev()
                .take_while(|&&character| character == b'\\' as u16),
        );
        command.push(b'"' as u16);
    }
    command.push(0);
    let application: Vec<u16> = executable.as_os_str().encode_wide().chain([0]).collect();
    let directory: Vec<u16> = executable
        .parent()
        .unwrap()
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: 0,
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    unsafe {
        if CreateProcessW(
            application.as_ptr(),
            command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_CONSOLE,
            std::ptr::null(),
            directory.as_ptr(),
            &startup,
            &mut process,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    Ok(process.dwProcessId)
}

pub fn stop_helper(pid: u32, executable: &Path) -> io::Result<()> {
    if !server_process(pid, executable) {
        return Ok(());
    }
    unsafe {
        FreeConsole();
        if AttachConsole(pid) == 0 {
            let error = io::Error::last_os_error();
            return if server_process(pid, executable) {
                Err(error)
            } else {
                Ok(())
            };
        }
        let mut processes = [0; 8];
        let len = GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32) as usize;
        if len != 2
            || !processes[..2].contains(&pid)
            || !processes[..2].contains(&std::process::id())
        {
            return Err(io::Error::other(
                "La consola del servidor contiene otros procesos.",
            ));
        }
        if SetConsoleCtrlHandler(None, 1) == 0 || GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    for _ in 0..180 {
        if !server_process(pid, executable) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(250));
    }
    Err(io::Error::other(
        "El servidor todavía no terminó de apagarse. Revisá su registro.",
    ))
}

pub fn stop(pid: u32, executable: &Path) -> io::Result<()> {
    let output = Command::new(std::env::current_exe()?)
        .arg("--stop-helper")
        .arg(pid.to_string())
        .arg(executable)
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    if output.status.success() || !server_process(pid, executable) {
        return Ok(());
    }
    Err(io::Error::other(
        String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    ))
}
