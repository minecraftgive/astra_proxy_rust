#[cfg(feature = "client")]
use crate::outbound::{append_socks_address, Stream};
#[cfg(feature = "client")]
use anyhow::Context;
#[cfg(any(feature = "client", feature = "server"))]
use anyhow::{bail, ensure, Result};
#[cfg(feature = "client")]
use astra_model::Target;
#[cfg(feature = "client")]
use std::net::{Ipv4Addr, Ipv6Addr};
#[cfg(any(feature = "client", feature = "server"))]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(feature = "client")]
pub async fn socks5(
    server: &str,
    username: Option<&str>,
    password: Option<&str>,
    target: &Target,
) -> Result<Stream> {
    let tcp = crate::egress::connect(server).await?;
    tcp.set_nodelay(true)?;
    socks5_on(tcp, username, password, target).await
}
/// Handshake on an already connected stream; no resolver or socket is opened here.
#[cfg(feature = "client")]
pub async fn socks5_on(
    mut tcp: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    username: Option<&str>,
    password: Option<&str>,
    target: &Target,
) -> Result<Stream> {
    ensure!(
        username.is_some() == password.is_some(),
        "SOCKS credentials must include both username and password"
    );
    ensure!(
        username.is_none_or(|v| v.len() <= 255) && password.is_none_or(|v| v.len() <= 255),
        "SOCKS credentials exceed wire limit"
    );
    let method = if username.is_some() { 2 } else { 0 };
    tcp.write_all(&[5, 1, method]).await?;
    let mut greeting = [0; 2];
    tcp.read_exact(&mut greeting).await?;
    if greeting != [5, method] {
        bail!("upstream SOCKS5 rejected authentication method");
    }
    if let (Some(user), Some(pass)) = (username, password) {
        let mut auth = vec![1, user.len() as u8];
        auth.extend_from_slice(user.as_bytes());
        auth.push(pass.len() as u8);
        auth.extend_from_slice(pass.as_bytes());
        tcp.write_all(&auth).await?;
        tcp.read_exact(&mut greeting).await?;
        if greeting != [1, 0] {
            bail!("upstream SOCKS5 authentication failed");
        }
    }
    let mut request = vec![5, 1, 0];
    append_socks_address(&mut request, target)?;
    tcp.write_all(&request).await?;
    let mut reply = [0; 4];
    tcp.read_exact(&mut reply).await?;
    if reply[0] != 5 || reply[2] != 0 {
        bail!("invalid upstream SOCKS5 CONNECT response");
    }
    if reply[1] != 0 {
        use std::io::{Error, ErrorKind};
        let kind = match reply[1] {
            3 => ErrorKind::NetworkUnreachable,
            4 => ErrorKind::HostUnreachable,
            5 => ErrorKind::ConnectionRefused,
            6 => ErrorKind::TimedOut,
            2 => ErrorKind::PermissionDenied,
            7 | 8 => ErrorKind::Unsupported,
            _ => ErrorKind::Other,
        };
        return Err(
            Error::new(kind, format!("upstream SOCKS5 CONNECT status {}", reply[1])).into(),
        );
    }
    let size = match reply[3] {
        1 => 4,
        4 => 16,
        3 => {
            let len = tcp.read_u8().await?;
            len as usize
        }
        other => bail!("unexpected SOCKS5 address type {other}"),
    };
    let mut discard = vec![0; size + 2];
    tcp.read_exact(&mut discard).await?;
    Ok(Box::new(tcp))
}

#[cfg(feature = "server")]
use crate::{
    accept::{secret, Request as Route},
    wire,
};
#[cfg(feature = "server")]
pub async fn accept<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    s: &mut S,
    users: &[crate::accept::User],
) -> Result<Route> {
    ensure!(s.read_u8().await? == 5, "SOCKS version");
    let n = s.read_u8().await? as usize;
    let mut methods = vec![0; n];
    s.read_exact(&mut methods).await?;
    if !methods.contains(&2) {
        s.write_all(&[5, 255]).await?;
        bail!("SOCKS requires authentication")
    };
    s.write_all(&[5, 2]).await?;
    ensure!(s.read_u8().await? == 1, "SOCKS auth version");
    let n = s.read_u8().await? as usize;
    let mut name = vec![0; n];
    s.read_exact(&mut name).await?;
    let n = s.read_u8().await? as usize;
    let mut password = vec![0; n];
    s.read_exact(&mut password).await?;
    let valid = users.iter().any(|u| {
        secret(u.name.as_bytes(), &name)
            & secret(u.password.as_ref().unwrap().as_bytes(), &password)
    });
    s.write_all(&[1, if valid { 0 } else { 1 }]).await?;
    ensure!(valid, "authentication failed");
    ensure!(s.read_u8().await? == 5, "SOCKS version");
    let cmd = s.read_u8().await?;
    ensure!(s.read_u8().await? == 0, "SOCKS reserved");
    if cmd == 3 {
        let kind = s.read_u8().await?;
        let count = match kind {
            1 => 4,
            4 => 16,
            3 => s.read_u8().await? as usize,
            _ => bail!("SOCKS address"),
        };
        let mut v = vec![0; count + 2];
        s.read_exact(&mut v).await?;
        return Ok(Route::SocksUdp);
    }
    ensure!(cmd == 1, "SOCKS command unsupported");
    Ok(Route::Tcp(wire::address(s, 0, false).await?))
}

#[cfg(feature = "client")]
pub async fn read_socks_request<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    client: &mut S,
) -> Result<(u8, Target)> {
    read_socks_request_with_auth(client, &[]).await
}
#[cfg(feature = "client")]
pub async fn read_socks_request_with_auth<
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
>(
    client: &mut S,
    users: &[String],
) -> Result<(u8, Target)> {
    if client.read_u8().await? != 5 {
        bail!("unsupported SOCKS version");
    }
    let count = client.read_u8().await? as usize;
    if count == 0 {
        bail!("no authentication methods offered");
    }
    let mut methods = vec![0; count];
    client.read_exact(&mut methods).await?;
    let method = if users.is_empty() { 0 } else { 2 };
    if !methods.contains(&method) {
        client.write_all(&[5, 255]).await?;
        bail!("SOCKS5 authentication method is not accepted");
    }
    client.write_all(&[5, method]).await?;
    if method == 2 {
        ensure!(
            client.read_u8().await? == 1,
            "invalid SOCKS5 authentication version"
        );
        let count = client.read_u8().await? as usize;
        let mut username = vec![0; count];
        client.read_exact(&mut username).await?;
        let count = client.read_u8().await? as usize;
        let mut password = vec![0; count];
        client.read_exact(&mut password).await?;
        use subtle::ConstantTimeEq;
        let valid = users
            .iter()
            .filter_map(|user| user.split_once(':'))
            .any(|(user, pass)| {
                bool::from(user.as_bytes().ct_eq(&username))
                    & bool::from(pass.as_bytes().ct_eq(&password))
            });
        client.write_all(&[1, if valid { 0 } else { 1 }]).await?;
        ensure!(valid, "SOCKS5 authentication failed");
    }
    let mut request = [0; 4];
    client.read_exact(&mut request).await?;
    if request[0] != 5 || request[2] != 0 {
        bail!("invalid SOCKS5 request header");
    }
    if !matches!(request[1], 1 | 3) {
        reply_socks5(client, 7).await?;
        bail!("SOCKS5 BIND is not supported");
    }
    let host = match request[3] {
        1 => {
            let mut ip = [0; 4];
            client.read_exact(&mut ip).await?;
            Ipv4Addr::from(ip).to_string()
        }
        4 => {
            let mut ip = [0; 16];
            client.read_exact(&mut ip).await?;
            Ipv6Addr::from(ip).to_string()
        }
        3 => {
            let size = client.read_u8().await? as usize;
            if size == 0 || size > 253 {
                bail!("invalid SOCKS5 hostname length");
            }
            let mut raw = vec![0; size];
            client.read_exact(&mut raw).await?;
            String::from_utf8(raw).context("SOCKS5 hostname is not UTF-8")?
        }
        other => bail!("unsupported SOCKS5 ATYP: {other}"),
    };
    let port = client.read_u16().await?;
    if port == 0 && request[1] == 1 {
        bail!("port must not be 0");
    }
    Ok((request[1], Target { host, port }))
}

#[cfg(feature = "client")]
pub async fn reply_socks5<S: tokio::io::AsyncWrite + Unpin>(
    client: &mut S,
    reply: u8,
) -> Result<()> {
    client
        .write_all(&[5, reply, 0, 1, 0, 0, 0, 0, 0, 0])
        .await?;
    Ok(())
}

pub mod udp;
