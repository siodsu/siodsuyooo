//! TLS carrier for the embedded core, using the `ring` provider (no AWS-LC).

use std::io;
use std::sync::Arc;

use tokio::net::TcpStream;

use crate::stream_transport::BoxedIoStream;

/// A certificate verifier that accepts anything. Only used for nodes that
/// explicitly set `insecure` (which is the user's explicit opt-in).
#[derive(Debug)]
struct NoCertificateVerification;

impl rustls::client::danger::ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![
            rustls::SignatureScheme::RSA_PKCS1_SHA256,
            rustls::SignatureScheme::ECDSA_NISTP256_SHA256,
            rustls::SignatureScheme::ECDSA_NISTP384_SHA384,
            rustls::SignatureScheme::ED25519,
        ]
    }
}

fn client_config(insecure: bool) -> io::Result<Arc<rustls::ClientConfig>> {
    // ring is used instead of aws-lc-rs to keep the build free of cmake/nasm.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?;

    let config = if insecure {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertificateVerification))
            .with_no_client_auth()
    } else {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        builder.with_root_certificates(roots).with_no_client_auth()
    };
    Ok(Arc::new(config))
}

/// Connects `stream` (a raw TCP socket) through TLS using `sni` as the server
/// name, returning a boxed byte stream.
pub async fn connect_tcp(
    stream: TcpStream,
    sni: &str,
    insecure: bool,
) -> io::Result<BoxedIoStream> {
    let config = client_config(insecure)?;
    let connector = tokio_rustls::TlsConnector::from(config);
    let server_name = rustls::pki_types::ServerName::try_from(sni.to_owned())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid SNI `{sni}`")))?;
    let tls = connector.connect(server_name, stream).await?;
    Ok(Box::new(tls))
}

/// Wraps an already-established carrier stream in TLS.
pub async fn wrap_tls(
    io: BoxedIoStream,
    sni: &str,
    insecure: bool,
) -> io::Result<BoxedIoStream> {
    let config = client_config(insecure)?;
    let connector = tokio_rustls::TlsConnector::from(config);
    let server_name = rustls::pki_types::ServerName::try_from(sni.to_owned())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid SNI `{sni}`")))?;
    let tls = connector.connect(server_name, io).await?;
    Ok(Box::new(tls))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[test]
    fn builds_insecure_and_verified_client_configs() {
        assert!(client_config(true).is_ok());
        assert!(client_config(false).is_ok());
    }

    #[tokio::test]
    async fn rejects_plain_tcp_server_as_tls() {
        // A plain-TCP listener will not complete a TLS handshake.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Send garbage that is not a TLS ServerHello.
            stream.write_all(b"NOT TLS").await.unwrap();
            let mut buf = [0u8; 64];
            let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut buf).await;
        });

        let tcp = TcpStream::connect(addr).await.unwrap();
        let result = connect_tcp(tcp, "127.0.0.1", true).await;
        assert!(result.is_err(), "plain TCP must not complete a TLS handshake");
    }
}
