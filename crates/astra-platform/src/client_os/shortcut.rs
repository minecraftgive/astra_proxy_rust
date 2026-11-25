//! Windows sign-in shortcut, argument quoting, and UAC elevation helpers.
use anyhow::{Context as _, Result};
use std::{
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Component, Path, PathBuf, Prefix},
};

pub fn startup_directory() -> Result<PathBuf> {
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_Startup, SHGetKnownFolderPath, KF_FLAG_DONT_VERIFY},
    };
    let mut pointer = std::ptr::null_mut();
    let status = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_Startup,
            KF_FLAG_DONT_VERIFY as u32,
            std::ptr::null_mut(),
            &mut pointer,
        )
    };
    let result = if status < 0 || pointer.is_null() {
        Err(anyhow::anyhow!(
            "Cannot locate Windows Startup directory (HRESULT 0x{:08X})",
            status as u32
        ))
    } else {
        let mut length = 0;
        unsafe {
            while *pointer.add(length) != 0 {
                length += 1;
            }
            Ok(PathBuf::from(OsString::from_wide(
                std::slice::from_raw_parts(pointer, length),
            )))
        }
    };
    unsafe { CoTaskMemFree(pointer.cast()) };
    result
}

/// Shell COM expects ordinary DOS/UNC paths, whereas canonicalize returns the
/// extended-length spelling. Keep UTF-16 intact, including non-Unicode names.
pub fn shell_path(path: &Path) -> OsString {
    let wide: Vec<_> = path.as_os_str().encode_wide().collect();
    let prefix: Vec<_> = r"\\?\".encode_utf16().collect();
    let unc: Vec<_> = r"UNC\".encode_utf16().collect();
    if let Some(tail) = wide.strip_prefix(&prefix[..]) {
        if let Some(tail) = tail.strip_prefix(&unc[..]) {
            return OsString::from_wide(&[&[b'\\' as u16, b'\\' as u16], tail].concat());
        }
        if tail.get(1) == Some(&(b':' as u16)) {
            return OsString::from_wide(tail);
        }
    }
    path.as_os_str().into()
}

pub fn wide_bytes(value: &OsStr) -> Vec<u8> {
    value.encode_wide().flat_map(u16::to_le_bytes).collect()
}

/// Windows argv quoting; there is no cmd.exe, PowerShell or percent expansion
/// when the shortcut launches the executable. Double trailing backslashes too.
pub fn quote_arguments(args: &[OsString]) -> Result<OsString> {
    let mut output = Vec::new();
    for (index, arg) in args.iter().enumerate() {
        if index != 0 {
            output.push(b' ' as u16);
        }
        output.push(b'"' as u16);
        let mut slashes = 0;
        for unit in arg.encode_wide() {
            anyhow::ensure!(unit != 0, "Startup arguments cannot contain NUL");
            if unit == b'\\' as u16 {
                slashes += 1;
                continue;
            }
            if unit == b'"' as u16 {
                output.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
            } else {
                output.extend(std::iter::repeat_n(b'\\' as u16, slashes));
            }
            slashes = 0;
            output.push(unit);
        }
        output.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
        output.push(b'"' as u16);
    }
    anyhow::ensure!(
        output.len() < 32_000,
        "Windows startup arguments are too long"
    );
    Ok(OsString::from_wide(&output))
}

pub fn create_shortcut(
    destination_path: &Path,
    executable: &Path,
    arguments: &OsStr,
    description: &str,
) -> Result<()> {
    // A dedicated apartment avoids changing the UI executor thread's COM mode.
    // Use IShellLinkW directly: WScript.Shell corrupts non-ANSI arguments even
    // when its automation properties receive Unicode strings.
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                create_shortcut_in_apartment(destination_path, executable, arguments, description)
            })
            .join()
            .map_err(|_| anyhow::anyhow!("Windows shortcut worker panicked"))?
    })
}

fn create_shortcut_in_apartment(
    destination_path: &Path,
    executable: &Path,
    arguments: &OsStr,
    description: &str,
) -> Result<()> {
    use windows::{
        core::{Interface, HSTRING, PCWSTR},
        Win32::{
            System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER},
            UI::{
                Shell::{IShellLinkW, ShellLink},
                WindowsAndMessaging::SW_SHOWNORMAL,
            },
        },
    };
    let _apartment = ComApartment::new()?;
    let executable = std::path::absolute(executable)?;
    let directory = wide(&shell_path(
        executable
            .parent()
            .context("Missing executable directory")?,
    ))?;
    let executable = wide(&shell_path(&executable))?;
    let arguments = wide(arguments)?;
    let destination = wide(&shell_path(destination_path))?;
    let description = HSTRING::from(description);
    unsafe {
        let shortcut: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .context("Create Windows sign-in shortcut")?;
        shortcut.SetPath(PCWSTR(executable.as_ptr()))?;
        shortcut.SetArguments(PCWSTR(arguments.as_ptr()))?;
        shortcut.SetWorkingDirectory(PCWSTR(directory.as_ptr()))?;
        shortcut.SetDescription(&description)?;
        // SetShowCmd only supports normal/maximized/minimized, not SW_HIDE.
        // The frontend uses the GUI subsystem; --silent never creates a window.
        shortcut.SetShowCmd(SW_SHOWNORMAL)?;
        let file: IPersistFile = shortcut.cast()?;
        file.Save(PCWSTR(destination.as_ptr()), true)
            .context("Write Windows sign-in shortcut")?;
    }
    Ok(())
}

fn wide(value: &OsStr) -> Result<Vec<u16>> {
    let mut value: Vec<_> = value.encode_wide().collect();
    anyhow::ensure!(!value.contains(&0), "Startup values cannot contain NUL");
    value.push(0);
    Ok(value)
}

struct ComApartment;
impl ComApartment {
    fn new() -> Result<Self> {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .context("Initialize Windows shortcut support")?;
        Ok(Self)
    }
}
impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
}

pub fn shell_program(program: &Path) -> Result<Vec<u16>> {
    let mut value: Vec<u16> = program.as_os_str().encode_wide().collect();
    anyhow::ensure!(!value.contains(&0), "Invalid installation helper path");
    match program.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(_) => {
                value.drain(..4);
            }
            Prefix::VerbatimUNC(_, _) => {
                value.splice(..8, [b'\\' as u16, b'\\' as u16]);
            }
            _ => {}
        },
        _ => {}
    }
    value.push(0);
    Ok(value)
}

pub fn elevate_runas(program: &Path, arguments: &[String], cancel_message: &str) -> Result<()> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        System::Threading::{GetExitCodeProcess, WaitForSingleObject},
        UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        },
    };
    struct Process(HANDLE);
    impl Drop for Process {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    let program = std::fs::canonicalize(program)?;
    anyhow::ensure!(
        program.is_file(),
        "Installation helper is not a regular file"
    );
    let program = shell_program(&program)?;
    let arguments: Vec<OsString> = arguments.iter().map(OsString::from).collect();
    let arguments: Vec<u16> = quote_arguments(&arguments)?
        .encode_wide()
        .chain(Some(0))
        .collect();
    let verb: Vec<u16> = "runas\0".encode_utf16().collect();
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of_val(&info) as u32;
    info.fMask = SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = program.as_ptr();
    info.lpParameters = arguments.as_ptr();
    info.nShow = 0;
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(std::io::Error::last_os_error()).context(cancel_message.to_owned());
    }
    anyhow::ensure!(
        !info.hProcess.is_null(),
        "Installation helper returned no process handle"
    );
    let process = Process(info.hProcess);
    anyhow::ensure!(
        unsafe { WaitForSingleObject(process.0, u32::MAX) } == WAIT_OBJECT_0,
        "Cannot wait for installation helper"
    );
    let mut code = 0;
    anyhow::ensure!(
        unsafe { GetExitCodeProcess(process.0, &mut code) } != 0,
        "Cannot read installation helper result"
    );
    anyhow::ensure!(code == 0, "Installation helper exited with code {code}");
    Ok(())
}

pub fn parse_arguments(arguments: &OsStr) -> Vec<OsString> {
    use windows_sys::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};
    let mut command: Vec<_> = "astra-tui.exe ".encode_utf16().collect();
    command.extend(arguments.encode_wide());
    command.push(0);
    let mut count = 0;
    let pointer = unsafe { CommandLineToArgvW(command.as_ptr(), &mut count) };
    assert!(!pointer.is_null());
    let mut parsed = Vec::new();
    for index in 1..count as usize {
        unsafe {
            let arg = *pointer.add(index);
            let mut length = 0;
            while *arg.add(length) != 0 {
                length += 1;
            }
            parsed.push(OsString::from_wide(std::slice::from_raw_parts(arg, length)));
        }
    }
    unsafe { LocalFree(pointer.cast()) };
    parsed
}

pub fn read_shortcut_fields(path: &Path) -> Result<(OsString, OsString, OsString)> {
    use windows::{
        core::{Interface, PCWSTR},
        Win32::{
            System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ},
            UI::{
                Shell::{IShellLinkW, ShellLink, SLGP_RAWPATH},
                WindowsAndMessaging::SW_SHOWNORMAL,
            },
        },
    };
    let _apartment = ComApartment::new()?;
    let path = wide(&shell_path(path))?;
    let mut arg_buffer = vec![0; 32_768];
    let mut exe_buffer = vec![0; 32_768];
    let mut dir_buffer = vec![0; 32_768];
    unsafe {
        let shortcut: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file: IPersistFile = shortcut.cast()?;
        file.Load(PCWSTR(path.as_ptr()), STGM_READ)?;
        shortcut.GetArguments(&mut arg_buffer)?;
        shortcut.GetPath(&mut exe_buffer, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
        shortcut.GetWorkingDirectory(&mut dir_buffer)?;
        anyhow::ensure!(shortcut.GetShowCmd()? == SW_SHOWNORMAL);
    }
    let decoded = |buffer: &[u16]| {
        OsString::from_wide(&buffer[..buffer.iter().position(|unit| *unit == 0).unwrap()])
    };
    Ok((
        decoded(&arg_buffer),
        decoded(&exe_buffer),
        decoded(&dir_buffer),
    ))
}

#[cfg(test)]
#[path = "../test/shortcut_test.rs"]
mod tests;
