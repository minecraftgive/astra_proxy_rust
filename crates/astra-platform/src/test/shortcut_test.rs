use super::*;
use std::{
    ffi::{OsStr, OsString},
    os::windows::ffi::OsStringExt,
    path::Path,
};

#[test]
fn extended_paths_are_compatible_with_windows_shell() {
    for (input, output) in [
        (
            r"\\?\C:\Astra space\astra-tui.exe",
            r"C:\Astra space\astra-tui.exe",
        ),
        (r"\\?\UNC\server\share\state", r"\\server\share\state"),
        (r"C:\Users\用户\state", r"C:\Users\用户\state"),
    ] {
        assert_eq!(shell_path(Path::new(input)), OsString::from(output));
    }
}

#[test]
fn native_shortcut_values_preserve_unicode_and_reject_embedded_nul() {
    let value = OsStr::new(r"C:\测试 ' ; $()\startup.lnk");
    let converted = wide(value).unwrap();
    assert_eq!(converted.last(), Some(&0));
    assert_eq!(
        OsString::from_wide(&converted[..converted.len() - 1]),
        value
    );
    assert!(wide(&OsString::from_wide(&[42, 0, 12])).is_err());
}
