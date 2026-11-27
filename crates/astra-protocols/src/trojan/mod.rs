#[cfg(feature = "client")]
use crate::outbound::append_socks_address;
#[cfg(feature = "server")]
use anyhow::ensure;
#[cfg(any(feature = "client", feature = "server"))]
use anyhow::{bail, Result};
#[cfg(feature = "client")]
use astra_model::Target;
#[cfg(feature = "server")]
use sha2::{Digest, Sha224};
#[cfg(feature = "server")]
use tokio::io::AsyncReadExt;

#[cfg(feature = "server")]
use crate::{
    accept::{secret, Request as Route},
    wire,
};
#[cfg(feature = "server")]
pub async fn accept<S: tokio::io::AsyncRead + Unpin>(
    stream: &mut S,
    users: &[crate::accept::User],
) -> Result<crate::accept::Request> {
    let mut hash = [0; 56];
    stream.read_exact(&mut hash).await?;
    ensure!(
        users.iter().any(|u| secret(
            hex::encode(Sha224::digest(u.password.as_ref().unwrap().as_bytes())).as_bytes(),
            &hash
        )),
        "authentication failed"
    );
    wire::crlf(stream).await?;
    let command = stream.read_u8().await?;
    let target = wire::address(stream, 0, false).await?;
    wire::crlf(stream).await?;
    let route = match command {
        1 => Route::Tcp(target),
        3 => Route::TrojanUdp,
        _ => bail!("Trojan command unsupported"),
    };
    Ok(route)
}

#[cfg(feature = "client")]
use crate::native::NativeOutbound;
#[cfg(feature = "client")]
pub(crate) async fn trojan_stream(
    outbound: &NativeOutbound,
    target: &astra_model::Target,
    command: u8,
) -> Result<Box<dyn meow_transport::Stream>> {
    let NativeOutbound::Trojan {
        server,
        port,
        password_hash,
        transport,
        dialer,
    } = outbound
    else {
        bail!("not a Trojan outbound");
    };
    use tokio::io::AsyncWriteExt;
    let tcp = dialer.dial(server, *port, false).await?;
    let mut stream = transport.connect(tcp).await?;
    let header = request(password_hash, command, target)?;
    stream.write_all(&header).await?;
    stream.flush().await?;
    Ok(stream)
}

#[cfg(feature = "client")]
pub fn request(password_hash: &str, command: u8, target: &Target) -> Result<Vec<u8>> {
    let mut header = password_hash.as_bytes().to_vec();
    header.extend_from_slice(b"\r\n");
    header.push(command);
    append_socks_address(&mut header, target)?;
    header.extend_from_slice(b"\r\n");
    Ok(header)
}
