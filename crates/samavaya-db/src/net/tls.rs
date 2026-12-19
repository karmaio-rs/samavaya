// Ported from SQLx: sqlx-core/src/net/tls/mod.rs and sqlx-core/src/net/tls/tls_rustls.rs

//! Rustls client configuration for the network backends.
//!
//! No cryptographic provider is selected here. A connector uses Rustls's process-wide default
//! provider, so the application must install one (for example with
//! `rustls_graviola::default_provider().install_default()`), or supply its own client
//! config to the driver instead.

use std::path::PathBuf;

use crate::error::Error;

/// X.509 certificate input, either a file path or PEM encoded certificate(s).
#[derive(Clone, Debug)]
pub(crate) enum CertificateInput {
    /// PEM encoded certificate(s).
    Inline(Vec<u8>),
    /// Path to a file containing PEM encoded certificate(s).
    File(PathBuf),
}

impl From<String> for CertificateInput {
    fn from(value: String) -> Self {
        // Leading and trailing whitespace/newlines
        let trimmed = value.trim();

        // Heuristic for PEM encoded inputs:
        // https://tools.ietf.org/html/rfc7468
        if trimmed.starts_with("-----BEGIN") && trimmed.ends_with("-----") {
            CertificateInput::Inline(value.as_bytes().to_vec())
        } else {
            CertificateInput::File(PathBuf::from(value))
        }
    }
}

impl CertificateInput {
    /// Returns the PEM data, reading the file on karmaio's blocking pool.
    #[cfg(feature = "tls")]
    async fn data(&self) -> Result<Vec<u8>, Error> {
        match self {
            CertificateInput::Inline(v) => Ok(v.clone()),
            CertificateInput::File(path) => {
                let path = path.clone();
                karmaio::runtime::spawn_blocking(move || std::fs::read(path))
                    .await
                    .map_err(|error| Error::Io(std::io::Error::other(error.to_string())))?
                    .map_err(Error::Io)
            }
        }
    }
}

/// The root certificates a connection verifies the server against.
#[derive(Clone, Debug)]
pub(crate) enum RootCerts {
    /// Only the certificate authorities in a file or PEM value.
    Certificates(CertificateInput),
    /// The operating system's trust store, through its own verifier on macOS, iOS, Windows and
    /// Android. Elsewhere, the system's certificate bundle, without revocation checks.
    System,
}

impl From<String> for RootCerts {
    /// Reads `system` as the operating system's trust store, as libpq's `sslrootcert` does, and
    /// any other value as a [`CertificateInput`].
    fn from(value: String) -> Self {
        if value == "system" {
            RootCerts::System
        } else {
            RootCerts::Certificates(CertificateInput::from(value))
        }
    }
}

impl std::fmt::Display for RootCerts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RootCerts::Certificates(certificates) => certificates.fmt(f),
            RootCerts::System => f.write_str("system"),
        }
    }
}

impl std::fmt::Display for CertificateInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CertificateInput::Inline(v) => write!(f, "{}", String::from_utf8_lossy(v.as_slice())),
            CertificateInput::File(path) => write!(f, "file: {}", path.display()),
        }
    }
}

/// How a connection verifies the server and authenticates itself.
#[cfg(feature = "tls")]
pub(crate) struct TlsConfig<'a> {
    pub(crate) accept_invalid_certs: bool,
    pub(crate) accept_invalid_hostnames: bool,
    pub(crate) root_certs: Option<&'a RootCerts>,
    pub(crate) client_cert_path: Option<&'a CertificateInput>,
    pub(crate) client_key_path: Option<&'a CertificateInput>,
}

#[cfg(feature = "tls")]
pub(crate) use karmaio::tls::TlsConnector;

/// Stands in for a TLS connector when the `tls` feature is disabled. It has no values, so a
/// connection without TLS support can never hold one.
#[cfg(not(feature = "tls"))]
#[derive(Clone, Debug)]
pub(crate) enum TlsConnector {}

/// Returns an error if this build does not support TLS.
pub(crate) fn error_if_unavailable() -> Result<(), Error> {
    if !cfg!(feature = "tls") {
        return Err(Error::Tls(
            "TLS upgrade required by connect options but samavaya-db was built without the `tls` feature".into(),
        ));
    }

    Ok(())
}

#[cfg(feature = "tls")]
pub(crate) use rustls_config::connector;

#[cfg(feature = "tls")]
mod rustls_config {
    use std::sync::Arc;

    use karmaio::tls::{
        TlsConnector,
        rustls::{
            self, CertificateError, ClientConfig, Error as TlsError, RootCertStore,
            client::{
                WebPkiServerVerifier,
                danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
            },
            crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
            pki_types::{
                CertificateDer, PrivateKeyDer, ServerName, UnixTime,
                pem::{self, PemObject},
            },
        },
    };

    use rustls_platform_verifier::Verifier;

    use super::{RootCerts, TlsConfig};
    use crate::error::Error;

    /// Builds a connector for `tls_config` with Rustls's process-wide default provider.
    ///
    /// # Errors
    ///
    /// Returns an error if no default provider is installed, if the server's certificate is to be
    /// verified without root certificates, if the system's root certificates are given without
    /// host name verification, or if a certificate or key cannot be read or parsed.
    pub(crate) async fn connector(tls_config: TlsConfig<'_>) -> Result<TlsConnector, Error> {
        let provider = CryptoProvider::get_default().cloned().ok_or_else(|| {
            Error::Tls(
                "no Rustls crypto provider is installed; install one with \
                 `CryptoProvider::install_default` or supply a client config"
                    .into(),
            )
        })?;

        let config = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(Error::tls)?;

        // authentication using user's key and its associated certificate
        let user_auth = match (tls_config.client_cert_path, tls_config.client_key_path) {
            (Some(cert_path), Some(key_path)) => {
                let cert_chain = certs_from_pem(cert_path.data().await?)?;
                let key_der = private_key_from_pem(key_path.data().await?)?;
                Some((cert_chain, key_der))
            }
            (None, None) => None,
            (_, _) => {
                return Err(Error::Configuration(
                    "user auth key and certs must be given together".into(),
                ));
            }
        };

        let config = if tls_config.accept_invalid_certs {
            let config = config
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(DummyTlsVerifier { provider }));
            match user_auth {
                Some((certs, key)) => config.with_client_auth_cert(certs, key).map_err(Error::tls)?,
                None => config.with_no_client_auth(),
            }
        } else {
            let ca = match tls_config.root_certs {
                Some(RootCerts::Certificates(ca)) => ca,
                Some(RootCerts::System) => {
                    if tls_config.accept_invalid_hostnames {
                        return Err(Error::Configuration(
                            "the system's root certificates need host name verification: use \
                             `sslmode=verify-full` (Postgres) or `ssl-mode=VERIFY_IDENTITY` (MySQL)"
                                .into(),
                        ));
                    }

                    let verifier = Verifier::new(provider).map_err(Error::tls)?;
                    let config = config.dangerous().with_custom_certificate_verifier(Arc::new(verifier));
                    let config = match user_auth {
                        Some((certs, key)) => config.with_client_auth_cert(certs, key).map_err(Error::tls)?,
                        None => config.with_no_client_auth(),
                    };
                    return Ok(TlsConnector::new(Arc::new(config)));
                }
                None => {
                    return Err(Error::Configuration(
                        "verifying the server's certificate needs root certificates: set \
                         `sslrootcert` (Postgres) or `ssl-ca` (MySQL) to a CA file, or to `system` \
                         for the operating system's trust store"
                            .into(),
                    ));
                }
            };

            // Only the given certificate authorities are trusted, never public roots besides.
            let mut cert_store = RootCertStore::empty();
            let data = ca.data().await?;

            for result in CertificateDer::pem_slice_iter(&data) {
                let Ok(cert) = result else {
                    return Err(Error::Tls(format!("Invalid certificate {ca}").into()));
                };

                cert_store.add(cert).map_err(|err| Error::Tls(err.into()))?;
            }

            if cert_store.is_empty() {
                return Err(Error::Configuration(
                    format!("no root certificates found in {ca}").into(),
                ));
            }

            if tls_config.accept_invalid_hostnames {
                let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(cert_store), provider)
                    .build()
                    .map_err(|err| Error::Tls(err.into()))?;

                let config = config
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(NoHostnameTlsVerifier { verifier }));
                match user_auth {
                    Some((certs, key)) => config.with_client_auth_cert(certs, key).map_err(Error::tls)?,
                    None => config.with_no_client_auth(),
                }
            } else {
                let config = config.with_root_certificates(cert_store);
                match user_auth {
                    Some((certs, key)) => config.with_client_auth_cert(certs, key).map_err(Error::tls)?,
                    None => config.with_no_client_auth(),
                }
            }
        };

        Ok(TlsConnector::new(Arc::new(config)))
    }

    fn certs_from_pem(pem: Vec<u8>) -> Result<Vec<CertificateDer<'static>>, Error> {
        CertificateDer::pem_slice_iter(&pem)
            .map(|result| result.map_err(|err| Error::Tls(err.into())))
            .collect()
    }

    fn private_key_from_pem(pem: Vec<u8>) -> Result<PrivateKeyDer<'static>, Error> {
        match PrivateKeyDer::from_pem_slice(&pem) {
            Ok(key) => Ok(key),
            Err(pem::Error::NoItemsFound) => Err(Error::Configuration("no keys found pem file".into())),
            Err(e) => Err(Error::Configuration(e.to_string().into())),
        }
    }

    /// Accepts any server certificate, for `sslmode` values that do not verify it.
    #[derive(Debug)]
    struct DummyTlsVerifier {
        provider: Arc<CryptoProvider>,
    }

    impl ServerCertVerifier for DummyTlsVerifier {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, TlsError> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, TlsError> {
            verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, TlsError> {
            verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
        }

        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.provider.signature_verification_algorithms.supported_schemes()
        }
    }

    /// Verifies the server certificate chain but not the host name, for `sslmode=verify-ca`.
    #[derive(Debug)]
    struct NoHostnameTlsVerifier {
        verifier: Arc<WebPkiServerVerifier>,
    }

    impl ServerCertVerifier for NoHostnameTlsVerifier {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            intermediates: &[CertificateDer<'_>],
            server_name: &ServerName<'_>,
            ocsp_response: &[u8],
            now: UnixTime,
        ) -> Result<ServerCertVerified, TlsError> {
            match self
                .verifier
                .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
            {
                Err(TlsError::InvalidCertificate(
                    CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
                )) => Ok(ServerCertVerified::assertion()),
                res => res,
            }
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, TlsError> {
            self.verifier.verify_tls12_signature(message, cert, dss)
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, TlsError> {
            self.verifier.verify_tls13_signature(message, cert, dss)
        }

        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.verifier.supported_verify_schemes()
        }
    }
}
