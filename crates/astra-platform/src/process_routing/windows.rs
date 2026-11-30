//! Dynamic WFP leases for application blocking and transport capture.
use std::{ffi::c_void, io, os::windows::ffi::OsStrExt, path::Path, ptr};
use windows_sys::Win32::{
    Foundation::HANDLE, NetworkManagement::WindowsFilteringPlatform::*,
    System::Rpc::RPC_C_AUTHN_WINNT,
};

fn checked(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

struct AppId(*mut FWP_BYTE_BLOB);
impl Drop for AppId {
    fn drop(&mut self) {
        unsafe { FwpmFreeMemory0((&mut self.0 as *mut *mut FWP_BYTE_BLOB).cast::<*mut c_void>()) }
    }
}

impl AppId {
    fn from_path(path: &Path) -> io::Result<Self> {
        let mut wide: Vec<_> = path.as_os_str().encode_wide().collect();
        if !path.is_absolute() || wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an absolute executable path",
            ));
        }
        wide.push(0);
        let mut application = ptr::null_mut();
        checked(unsafe { FwpmGetAppIdFromFileName0(wide.as_ptr(), &mut application) })?;
        Ok(Self(application))
    }
}

struct Engine(HANDLE);
// WFP engine handles have no thread affinity. The owning wrapper closes the
// handle once and operations on its transaction state need exclusive access.
unsafe impl Send for Engine {}
impl Engine {
    fn open() -> io::Result<Self> {
        Self::with_flags(FWPM_SESSION_FLAG_DYNAMIC)
    }

    fn with_flags(flags: u32) -> io::Result<Self> {
        let session = FWPM_SESSION0 {
            flags,
            txnWaitTimeoutInMSec: 3000,
            ..Default::default()
        };
        let mut handle = ptr::null_mut();
        checked(unsafe {
            FwpmEngineOpen0(
                ptr::null(),
                RPC_C_AUTHN_WINNT,
                ptr::null(),
                &session,
                &mut handle,
            )
        })?;
        Ok(Self(handle))
    }
}
impl Drop for Engine {
    fn drop(&mut self) {
        unsafe {
            FwpmEngineClose0(self.0);
        }
    }
}

/// A complete IPv4+IPv6 filter set owned by a dynamic WFP session.
pub struct BlockLease {
    _engine: Engine,
}

impl BlockLease {
    pub fn acquire(path: &Path) -> io::Result<Self> {
        let application = AppId::from_path(path)?;
        let engine = Engine::open()?;
        let handle = engine.0;
        checked(unsafe { FwpmTransactionBegin0(handle, 0) })?;
        let mut title: Vec<u16> = "Astra process routing"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        for layer in [
            FWPM_LAYER_ALE_AUTH_CONNECT_V4,
            FWPM_LAYER_ALE_AUTH_CONNECT_V6,
        ] {
            for protocol in [6, 17] {
                let mut conditions = [
                    FWPM_FILTER_CONDITION0 {
                        fieldKey: FWPM_CONDITION_ALE_APP_ID,
                        matchType: FWP_MATCH_EQUAL,
                        conditionValue: FWP_CONDITION_VALUE0 {
                            r#type: FWP_BYTE_BLOB_TYPE,
                            Anonymous: FWP_CONDITION_VALUE0_0 {
                                byteBlob: application.0,
                            },
                        },
                    },
                    FWPM_FILTER_CONDITION0 {
                        fieldKey: FWPM_CONDITION_IP_PROTOCOL,
                        matchType: FWP_MATCH_EQUAL,
                        conditionValue: FWP_CONDITION_VALUE0 {
                            r#type: FWP_UINT8,
                            Anonymous: FWP_CONDITION_VALUE0_0 { uint8: protocol },
                        },
                    },
                    FWPM_FILTER_CONDITION0 {
                        fieldKey: FWPM_CONDITION_FLAGS,
                        matchType: FWP_MATCH_FLAGS_NONE_SET,
                        conditionValue: FWP_CONDITION_VALUE0 {
                            r#type: FWP_UINT32,
                            Anonymous: FWP_CONDITION_VALUE0_0 {
                                uint32: FWP_CONDITION_FLAG_IS_REAUTHORIZE,
                            },
                        },
                    },
                ];
                let filter = FWPM_FILTER0 {
                    displayData: FWPM_DISPLAY_DATA0 {
                        name: title.as_mut_ptr(),
                        description: ptr::null_mut(),
                    },
                    layerKey: layer,
                    subLayerKey: FWPM_SUBLAYER_UNIVERSAL,
                    numFilterConditions: conditions.len() as u32,
                    filterCondition: conditions.as_mut_ptr(),
                    action: FWPM_ACTION0 {
                        r#type: FWP_ACTION_BLOCK,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                checked(unsafe {
                    FwpmFilterAdd0(handle, &filter, ptr::null_mut(), ptr::null_mut())
                })?;
            }
        }
        checked(unsafe { FwpmTransactionCommit0(handle) })?;
        Ok(Self { _engine: engine })
    }
}

pub mod netfilter;
pub mod udp;

/// A dynamic sublayer acts as a system-wide ownership claim on the WFP app ID.
pub struct AppClaim(#[allow(dead_code)] Engine);
impl AppClaim {
    pub fn acquire(path: &Path) -> io::Result<Self> {
        use sha2::{Digest, Sha256};
        use windows_sys::core::GUID;
        let app = AppId::from_path(path)?;
        let key = unsafe { std::slice::from_raw_parts((*app.0).data, (*app.0).size as usize) };
        let own = AppId::from_path(&std::env::current_exe()?)?;
        let own_id = unsafe { std::slice::from_raw_parts((*own.0).data, (*own.0).size as usize) };
        if key == own_id {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot capture the forwarding executable",
            ));
        }
        let digest = Sha256::new()
            .chain_update(b"AstraRoute/app/1")
            .chain_update(key)
            .finalize();
        let mut name: Vec<u16> = "Astra bound executable"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let engine = Engine::open()?;
        let layer = FWPM_SUBLAYER0 {
            subLayerKey: GUID::from_u128(u128::from_le_bytes(digest[..16].try_into().unwrap())),
            displayData: FWPM_DISPLAY_DATA0 {
                name: name.as_mut_ptr(),
                description: ptr::null_mut(),
            },
            ..Default::default()
        };
        checked(unsafe { FwpmSubLayerAdd0(engine.0, &layer, ptr::null_mut()) })?;
        Ok(Self(engine))
    }
}

mod redirect;
pub use redirect::{RedirectContext, TcpRedirector};

#[cfg(test)]
#[path = "../test/windows_capture_test.rs"]
mod tests;
