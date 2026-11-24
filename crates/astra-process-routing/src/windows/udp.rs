use super::*;
use std::{
    fs::{File, OpenOptions},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use windows_sys::{core::GUID, Win32::System::IO::DeviceIoControl};

const BASE: u128 = 0x7c593b11_f1de_455a_83af_7d77f0d63000;
const CALLOUTS: [(GUID, GUID); 4] = [
    (
        FWPM_LAYER_ALE_FLOW_ESTABLISHED_V4,
        GUID::from_u128(BASE + 1),
    ),
    (
        FWPM_LAYER_ALE_FLOW_ESTABLISHED_V6,
        GUID::from_u128(BASE + 2),
    ),
    (FWPM_LAYER_DATAGRAM_DATA_V4, GUID::from_u128(BASE + 3)),
    (FWPM_LAYER_DATAGRAM_DATA_V6, GUID::from_u128(BASE + 4)),
];

fn control(file: &File, op: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            (0x12 << 16) | (3 << 14) | ((0x800 + op) << 2),
            input.as_ptr().cast(),
            input.len() as u32,
            output.as_mut_ptr().cast(),
            output.len() as u32,
            &mut n,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

pub struct UdpCapture {
    _engine: Engine,
    file: File,
    ready: std::sync::Arc<OwnedHandle>,
}
#[derive(Debug)]
pub struct CapturedDatagram<'a> {
    pub flow: u64,
    pub binding: u32,
    pub source: SocketAddr,
    pub destination: SocketAddr,
    pub bytes: &'a [u8],
}
pub const RECEIVE_SIZE: usize = 56 + 65527;

impl UdpCapture {
    pub fn open(paths: &[(&Path, u32)]) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(r"\\.\AstraRouteUdp")?;
        let handle = unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(ptr::null(), 1, 0, ptr::null())
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let ready = std::sync::Arc::new(unsafe { OwnedHandle::from_raw_handle(handle) });
        control(&file, 3, &(handle as usize).to_le_bytes(), &mut [])?;
        let mut id = [0; 4];
        if control(&file, 0, &[], &mut id)? != 4 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let broker = u32::from_le_bytes(id);
        super::redirect::ensure_callouts(&CALLOUTS)?;
        let engine = Engine::open()?;
        super::redirect::transaction(&engine, || {
            for (index, (layer, callout)) in CALLOUTS.into_iter().enumerate() {
                if index >= 2 {
                    add_filter(
                        &engine,
                        layer,
                        callout,
                        None,
                        0,
                        FWP_ACTION_CALLOUT_UNKNOWN,
                    )?;
                } else {
                    for &(path, binding) in paths {
                        let app = AppId::from_path(path)?;
                        add_filter(
                            &engine,
                            layer,
                            callout,
                            Some(&app),
                            (u64::from(broker) << 32) | u64::from(binding),
                            FWP_ACTION_CALLOUT_INSPECTION,
                        )?;
                    }
                }
            }
            Ok(())
        })?;
        Ok(Self {
            _engine: engine,
            file,
            ready,
        })
    }

    pub fn channel(&self) -> io::Result<(File, std::sync::Arc<OwnedHandle>)> {
        Ok((self.file.try_clone()?, self.ready.clone()))
    }
}
fn add_filter(
    engine: &Engine,
    layer: GUID,
    callout: GUID,
    app: Option<&AppId>,
    context: u64,
    action: FWP_ACTION_TYPE,
) -> io::Result<()> {
    let mut name: Vec<u16> = "Astra process UDP route"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut conditions = vec![FWPM_FILTER_CONDITION0 {
        fieldKey: FWPM_CONDITION_IP_PROTOCOL,
        matchType: FWP_MATCH_EQUAL,
        conditionValue: FWP_CONDITION_VALUE0 {
            r#type: FWP_UINT8,
            Anonymous: FWP_CONDITION_VALUE0_0 { uint8: 17 },
        },
    }];
    if let Some(app) = app {
        conditions.push(FWPM_FILTER_CONDITION0 {
            fieldKey: FWPM_CONDITION_ALE_APP_ID,
            matchType: FWP_MATCH_EQUAL,
            conditionValue: FWP_CONDITION_VALUE0 {
                r#type: FWP_BYTE_BLOB_TYPE,
                Anonymous: FWP_CONDITION_VALUE0_0 { byteBlob: app.0 },
            },
        });
    }
    let filter = FWPM_FILTER0 {
        flags: if app.is_none() {
            FWPM_FILTER_FLAG_PERMIT_IF_CALLOUT_UNREGISTERED
        } else {
            0
        },
        displayData: FWPM_DISPLAY_DATA0 {
            name: name.as_mut_ptr(),
            description: ptr::null_mut(),
        },
        layerKey: layer,
        subLayerKey: super::redirect::ROUTING_SUBLAYER,
        numFilterConditions: conditions.len() as u32,
        filterCondition: conditions.as_mut_ptr(),
        action: FWPM_ACTION0 {
            r#type: action,
            Anonymous: FWPM_ACTION0_0 {
                calloutKey: callout,
            },
        },
        Anonymous: FWPM_FILTER0_0 {
            rawContext: context,
        },
        ..Default::default()
    };
    checked(unsafe { FwpmFilterAdd0(engine.0, &filter, ptr::null_mut(), ptr::null_mut()) })
}
pub fn read_datagram<'a>(
    file: &File,
    buffer: &'a mut [u8],
) -> io::Result<Option<CapturedDatagram<'a>>> {
    let n = control(file, 1, &[], buffer)?;
    if n == 0 {
        return Ok(None);
    }
    parse_datagram(buffer.get(..n).ok_or(io::ErrorKind::InvalidData)?).map(Some)
}
fn parse_datagram(b: &[u8]) -> io::Result<CapturedDatagram<'_>> {
    if !(56..=RECEIVE_SIZE).contains(&b.len()) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let family = u16::from_le_bytes(b[16..18].try_into().unwrap());
    let index = u32::from_le_bytes(b[12..16].try_into().unwrap());
    let addr = |offset: usize, port: usize| -> io::Result<SocketAddr> {
        let port = u16::from_le_bytes(b[port..port + 2].try_into().unwrap());
        match family {
            2 => Ok((
                Ipv4Addr::from(<[u8; 4]>::try_from(&b[offset..offset + 4]).unwrap()),
                port,
            )
                .into()),
            23 => {
                let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&b[offset..offset + 16]).unwrap());
                Ok(SocketAddr::V6(SocketAddrV6::new(
                    ip,
                    port,
                    0,
                    if ip.is_unicast_link_local() { index } else { 0 },
                )))
            }
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    };
    Ok(CapturedDatagram {
        flow: u64::from_le_bytes(b[..8].try_into().unwrap()),
        binding: u32::from_le_bytes(b[8..12].try_into().unwrap()),
        source: addr(24, 18)?,
        destination: addr(40, 20)?,
        bytes: &b[56..],
    })
}
pub fn reply_datagram(file: &File, flow: u64, bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > 65527 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut input = Vec::with_capacity(8 + bytes.len());
    input.extend_from_slice(&flow.to_le_bytes());
    input.extend_from_slice(bytes);
    control(file, 2, &input, &mut []).map(drop)
}

/// A bounded wait also releases the waiter when a core shuts down while idle.
pub async fn wait_readable(event: std::sync::Arc<OwnedHandle>) -> io::Result<()> {
    tokio::task::spawn_blocking(move || {
        let result = unsafe {
            windows_sys::Win32::System::Threading::WaitForSingleObject(event.as_raw_handle(), 500)
        };
        match result {
            0 | 258 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    })
    .await?
}
