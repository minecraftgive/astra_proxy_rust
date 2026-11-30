//! Packed C ABI from the NetFilter SDK WFP headers (nfdriver.h and nfevents.h).
use std::{ffi::CStr, io, os::windows::ffi::OsStrExt, path::Path};
use windows_sys::Win32::{
    Foundation::{FreeLibrary, HMODULE},
    System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
};

pub type Addr = [u8; 28];
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct TcpInfo {
    pub flags: u32,
    pub pid: u32,
    pub direction: u8,
    pub family: u16,
    pub local: Addr,
    pub remote: Addr,
}
#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct UdpInfo {
    pub pid: u32,
    pub family: u16,
    pub local: Addr,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct RuleEx {
    pub protocol: i32,
    pub pid: u32,
    pub direction: u8,
    pub local_port: u16,
    pub remote_port: u16,
    pub family: u16,
    pub local_ip: [u8; 16],
    pub local_mask: [u8; 16],
    pub remote_ip: [u8; 16],
    pub remote_mask: [u8; 16],
    pub flags: u32,
    pub name: [u16; 260],
    pub port_ranges: [u16; 4],
    pub redirect: Addr,
    pub proxy_pid: u32,
}

pub type TcpData = unsafe extern "C" fn(u64, *const u8, i32);
pub type UdpData = unsafe extern "C" fn(u64, *const u8, *const u8, i32, *const u8);
#[repr(C, packed)]
pub struct Events {
    pub start: extern "C" fn(),
    pub end: extern "C" fn(),
    pub tcp_request: unsafe extern "C" fn(u64, *mut TcpInfo),
    pub tcp_connected: unsafe extern "C" fn(u64, *mut TcpInfo),
    pub tcp_closed: unsafe extern "C" fn(u64, *mut TcpInfo),
    pub tcp_recv: TcpData,
    pub tcp_send: TcpData,
    pub tcp_can_recv: extern "C" fn(u64),
    pub tcp_can_send: extern "C" fn(u64),
    pub udp_created: unsafe extern "C" fn(u64, *mut UdpInfo),
    pub udp_request: unsafe extern "C" fn(u64, *mut std::ffi::c_void),
    pub udp_closed: unsafe extern "C" fn(u64, *mut UdpInfo),
    pub udp_recv: UdpData,
    pub udp_send: UdpData,
    pub udp_can_recv: extern "C" fn(u64),
    pub udp_can_send: extern "C" fn(u64),
}
type PostTcp = unsafe extern "C" fn(u64, *const u8, i32) -> i32;
type PostUdp = unsafe extern "C" fn(u64, *const u8, *const u8, i32, *const u8) -> i32;
pub struct Api {
    _dll: Library,
    pub init: unsafe extern "C" fn(*const i8, *const Events) -> i32,
    pub options: unsafe extern "C" fn(u32, u32),
    pub free: unsafe extern "C" fn(),
    pub rules: unsafe extern "C" fn(*const RuleEx, i32) -> i32,
    pub tcp_send: PostTcp,
    pub tcp_recv: PostTcp,
    pub udp_send: PostUdp,
    pub udp_recv: PostUdp,
    pub udp_info: unsafe extern "C" fn(u64, *mut UdpInfo) -> i32,
    pub udp_disable: unsafe extern "C" fn(u64) -> i32,
    pub image: unsafe extern "C" fn(u32, *mut u16, u32) -> i32,
}
struct Library(HMODULE);
// A loaded DLL's code is shared between SDK callback threads until nf_free has joined them.
unsafe impl Send for Library {}
unsafe impl Sync for Library {}
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}
impl Api {
    pub fn load(path: &Path) -> io::Result<Self> {
        let mut wide: Vec<_> = path.as_os_str().encode_wide().collect();
        if !path.is_absolute() || wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an absolute DLL path",
            ));
        }
        wide.push(0);
        let handle = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if handle.is_null() {
            let source = io::Error::last_os_error();
            return Err(io::Error::new(
                source.kind(),
                format!("load {}: {source}", path.display()),
            ));
        }
        let dll = Library(handle);
        let symbol = |name: &CStr| {
            unsafe { GetProcAddress(dll.0, name.as_ptr().cast()) }
                .ok_or_else(|| io::Error::other(format!("missing nfapi.dll export {name:?}")))
        };
        // GetProcAddress erases the function type. Each destination below uses
        // the C (__cdecl) signature from nfapi.h, including on 32-bit Windows.
        macro_rules! get {
            ($name:literal) => {
                unsafe { std::mem::transmute(symbol($name)?) }
            };
        }
        Ok(Self {
            init: get!(c"nf_init"),
            options: get!(c"nf_setOptions"),
            free: get!(c"nf_free"),
            rules: get!(c"nf_setRulesEx"),
            tcp_send: get!(c"nf_tcpPostSend"),
            tcp_recv: get!(c"nf_tcpPostReceive"),
            udp_send: get!(c"nf_udpPostSend"),
            udp_recv: get!(c"nf_udpPostReceive"),
            udp_info: get!(c"nf_getUDPConnInfo"),
            udp_disable: get!(c"nf_udpDisableFiltering"),
            image: get!(c"nf_getProcessNameFromKernel"),
            _dll: dll,
        })
    }
}
const _: () = {
    use std::mem::{align_of, offset_of, size_of};
    assert!(size_of::<RuleEx>() == 643 && offset_of!(RuleEx, name) == 83);
    assert!(size_of::<TcpInfo>() == 67 && offset_of!(TcpInfo, local) == 11);
    assert!(size_of::<UdpInfo>() == 34);
    assert!(align_of::<Events>() == 1 && size_of::<Events>() == 16 * size_of::<usize>());
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loader_rejects_relative_library_path() {
        let error = Api::load(Path::new("nfapi.dll")).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    #[ignore = "requires a matching C API nfapi.dll in ASTRA_TEST_NFAPI_DLL"]
    fn resolve_sdk_exports_without_driver() {
        let path = std::env::var_os("ASTRA_TEST_NFAPI_DLL").unwrap();
        Api::load(Path::new(&path)).unwrap();
    }
}
