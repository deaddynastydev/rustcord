//! TLS stack sanity: the pure-Rust rustcrypto-backed rustls config must
//! build, and a client connection must be constructible without network.

#[test]
fn rustls_client_config_builds() {
    let config = rustcord_media::http::client_config().expect("client config");

    // Instantiating a connection does no network I/O; it verifies the
    // config + server name are usable.
    let name: rustls::pki_types::ServerName<'static> = "example.com".try_into().expect("dns name");
    rustls::ClientConnection::new(config, name).expect("client connection");
}
