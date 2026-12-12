//! TUN backend for Rustcord's virtual LAN.
//!
//! On Windows this creates a Wintun adapter (requires `wintun.dll` next to the
//! executable and administrator rights); on Linux it opens `/dev/net/tun`.
//! Other platforms compile to a stub that reports [`VpnError::Unsupported`],
//! so the messenger still builds for Android and macOS.
//!
//! The tokenizer-free design keeps this crate small: the overlay carries raw
//! IPv4 datagrams in [`rustcord_proto::Frame::IpPacket`], the client maps the
//! destination to a peer, and this crate moves bytes between the OS interface
//! and that transport.

#![forbid(unsafe_code)]

pub mod firewall;
pub mod route;

use std::net::Ipv4Addr;

use thiserror::Error;

pub use route::{dest_ip, is_virtual, normalize, packet_len, payload, src_ip, virtual_ip};

/// Errors returned by the TUN backend.
#[derive(Debug, Error)]
pub enum VpnError {
    /// The platform has no TUN implementation in this build.
    #[error("TUN is not supported on this platform")]
    Unsupported,
    /// The device could not be created (usually missing rights or wintun.dll).
    #[error("cannot open TUN device: {0}")]
    Open(String),
    /// Firewall integration requires administrator rights.
    #[error("administrator rights required: {0}")]
    Elevation(String),
    /// Reading or writing the interface failed.
    #[error("TUN I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Result alias for this crate.
pub type Result<T, E = VpnError> = std::result::Result<T, E>;

/// Configuration for the virtual interface.
#[derive(Debug, Clone)]
pub struct VpnConfig {
    /// Adapter name shown by the OS.
    pub name: String,
    /// This node's address inside the virtual LAN.
    pub address: Ipv4Addr,
    /// Network mask (`255.255.0.0` by default).
    pub netmask: Ipv4Addr,
    /// Interface MTU. 1400 leaves room for the overlay envelope.
    pub mtu: u16,
}

impl Default for VpnConfig {
    fn default() -> Self {
        Self {
            name: "Cup-string-Cup".to_owned(),
            address: Ipv4Addr::new(10, 144, 0, 2),
            netmask: Ipv4Addr::new(255, 255, 0, 0),
            mtu: 1400,
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
mod platform {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::{Result, VpnConfig, VpnError};

    /// An open TUN interface with async read/write halves.
    pub struct TunDevice {
        reader: tokio::io::ReadHalf<tun::AsyncDevice>,
        writer: tokio::io::WriteHalf<tun::AsyncDevice>,
        buffer_size: usize,
    }

    impl TunDevice {
        /// Creates and configures the interface.
        ///
        /// # Errors
        /// Returns [`VpnError::Open`] when the OS rejects the adapter, which is
        /// typically due to missing administrator rights or `wintun.dll`.
        pub fn open(config: &VpnConfig) -> Result<Self> {
            let [a, b, c, d] = config.address.octets();
            let [na, nb, nc, nd] = config.netmask.octets();
            let mut tun_config = tun::Configuration::default();
            tun_config
                .tun_name(&config.name)
                .address((a, b, c, d))
                .netmask((na, nb, nc, nd))
                .mtu(config.mtu)
                .up();

            let device =
                tun::create_as_async(&tun_config).map_err(|err| VpnError::Open(err.to_string()))?;
            let buffer_size = usize::from(config.mtu) + tun::PACKET_INFORMATION_LENGTH;
            let (reader, writer) = tokio::io::split(device);
            Ok(Self {
                reader,
                writer,
                buffer_size,
            })
        }

        /// Buffer size that fits an MTU-sized packet plus the wintun header.
        #[must_use]
        pub fn buffer_size(&self) -> usize {
            self.buffer_size
        }

        /// Reads one packet from the interface.
        ///
        /// # Errors
        /// Propagates OS read errors.
        pub async fn recv(&mut self, buffer: &mut [u8]) -> Result<usize> {
            Ok(self.reader.read(buffer).await?)
        }

        /// Writes one IPv4 packet to the interface.
        ///
        /// # Errors
        /// Propagates OS write errors.
        pub async fn send(&mut self, packet: &[u8]) -> Result<()> {
            self.writer.write_all(packet).await?;
            self.writer.flush().await?;
            Ok(())
        }

        /// Splits the interface into independent read and write halves.
        #[must_use]
        pub fn split(self) -> (TunReader, TunWriter) {
            (
                TunReader {
                    reader: self.reader,
                    buffer_size: self.buffer_size,
                },
                TunWriter {
                    writer: self.writer,
                },
            )
        }
    }

    /// Read half of a TUN interface.
    pub struct TunReader {
        reader: tokio::io::ReadHalf<tun::AsyncDevice>,
        buffer_size: usize,
    }

    impl TunReader {
        /// Buffer size that fits one MTU-sized packet plus the wintun header.
        #[must_use]
        pub fn buffer_size(&self) -> usize {
            self.buffer_size
        }

        /// Reads one packet from the interface.
        ///
        /// # Errors
        /// Propagates OS read errors.
        pub async fn recv(&mut self, buffer: &mut [u8]) -> Result<usize> {
            Ok(self.reader.read(buffer).await?)
        }
    }

    /// Write half of a TUN interface.
    pub struct TunWriter {
        writer: tokio::io::WriteHalf<tun::AsyncDevice>,
    }

    impl TunWriter {
        /// Writes one IPv4 packet to the interface.
        ///
        /// # Errors
        /// Propagates OS write errors.
        pub async fn send(&mut self, packet: &[u8]) -> Result<()> {
            self.writer.write_all(packet).await?;
            self.writer.flush().await?;
            Ok(())
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
mod platform {
    use super::{Result, VpnConfig, VpnError};

    /// Stub used on platforms without an in-tree TUN backend.
    pub struct TunDevice;

    impl TunDevice {
        /// Always fails on unsupported platforms.
        ///
        /// # Errors
        /// Always [`VpnError::Unsupported`].
        pub fn open(_config: &VpnConfig) -> Result<Self> {
            Err(VpnError::Unsupported)
        }

        /// Always fails on unsupported platforms.
        #[must_use]
        pub fn buffer_size(&self) -> usize {
            0
        }

        /// Always fails on unsupported platforms.
        ///
        /// # Errors
        /// Always [`VpnError::Unsupported`].
        pub async fn recv(&mut self, _buffer: &mut [u8]) -> Result<usize> {
            Err(VpnError::Unsupported)
        }

        /// Always fails on unsupported platforms.
        ///
        /// # Errors
        /// Always [`VpnError::Unsupported`].
        pub async fn send(&mut self, _packet: &[u8]) -> Result<()> {
            Err(VpnError::Unsupported)
        }

        /// Splits the device into read and write halves.
        pub fn split(self) -> (TunReader, TunWriter) {
            (TunReader, TunWriter)
        }
    }

    /// Stub read half.
    pub struct TunReader;

    impl TunReader {
        /// Always zero on unsupported platforms.
        #[must_use]
        pub fn buffer_size(&self) -> usize {
            0
        }

        /// Always fails on unsupported platforms.
        ///
        /// # Errors
        /// Always [`VpnError::Unsupported`].
        pub async fn recv(&mut self, _buffer: &mut [u8]) -> Result<usize> {
            Err(VpnError::Unsupported)
        }
    }

    /// Stub write half.
    pub struct TunWriter;

    impl TunWriter {
        /// Always fails on unsupported platforms.
        ///
        /// # Errors
        /// Always [`VpnError::Unsupported`].
        pub async fn send(&mut self, _packet: &[u8]) -> Result<()> {
            Err(VpnError::Unsupported)
        }
    }
}

pub use platform::{TunDevice, TunReader, TunWriter};
