use crate::config::OutboundConfig;
use anyhow::{bail, Result};
use astra_model::Target;
use tokio::io::{AsyncRead, AsyncWrite};

pub trait Duplex: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T> Duplex for T where T: AsyncRead + AsyncWrite + Unpin + Send {}
pub type Stream = Box<dyn Duplex>;

use crate::{http::http_connect, socks5::socks5};

pub async fn open(target: &Target, outbound: Option<&OutboundConfig>) -> Result<Stream> {
    match outbound {
        Some(OutboundConfig::Native { .. }) => bail!("native outbound was not initialized"),
        None => {
            let stream = crate::egress::connect((target.host.as_str(), target.port)).await?;
            stream.set_nodelay(true)?;
            Ok(Box::new(stream))
        }
        Some(OutboundConfig::Socks5 {
            server,
            username,
            password,
            ..
        }) => socks5(server, username.as_deref(), password.as_deref(), target).await,
        Some(OutboundConfig::Http {
            server,
            username,
            password,
            ..
        }) => http_connect(server, username.as_deref(), password.as_deref(), target).await,
    }
}

/// SOCKS5 addressing, also used by Trojan but NOT VLESS.
pub fn append_socks_address(out: &mut Vec<u8>, target: &Target) -> Result<()> {
    out.extend(crate::wire::encode(target, 0)?);
    Ok(())
}

#[cfg(test)]
#[path = "test/outbound_test.rs"]
mod tests;

/// All legacy handshakes use the supplied dialer; they cannot bypass a chain.
pub async fn open_with_dialer(
    target: &Target,
    config: &OutboundConfig,
    dialer: &dyn meow_proxy::dialer::TcpDialer,
) -> Result<Stream> {
    let server = match config {
        OutboundConfig::Socks5 { server, .. } | OutboundConfig::Http { server, .. } => server,
        _ => bail!("native outbound requires its compiled adapter"),
    };
    let endpoint = crate::http::authority_target(server)?;
    let stream = dialer.dial(&endpoint.host, endpoint.port, false).await?;
    match config {
        OutboundConfig::Socks5 {
            username, password, ..
        } => {
            crate::socks5::socks5_on(stream, username.as_deref(), password.as_deref(), target).await
        }
        OutboundConfig::Http {
            username, password, ..
        } => {
            crate::http::http_connect_on(stream, username.as_deref(), password.as_deref(), target)
                .await
        }
        _ => unreachable!(),
    }
}
