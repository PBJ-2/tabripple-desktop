//! TLS 클라이언트 설정: 웹 루트 인증서(`webpki-roots`)와 호출자가 더한 시험용 루트, ring 암호 공급자, HTTP/1.1만 협상.
//! 근거: `rustls` 0.23·`tokio-rustls` 0.26·`webpki-roots` 공개 문서, RFC 8446(TLS 1.3), RFC 6066(SNI), RFC 6125(서버 이름 검증). 확인일 2026-11-17.
use rustls::pki_types::{pem::PemObject, CertificateDer};
use rustls::{ClientConfig, RootCertStore};
use std::sync::Arc;

/// `extra_root_pem`에 PEM 인증서가 하나라도 있으면 기본 루트에 더한다(시험용). 읽을 수 없는 PEM이면 오류.
pub fn client_config(extra_root_pem: &[u8]) -> Result<Arc<ClientConfig>, String> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if !extra_root_pem.is_empty() {
        let mut added = 0usize;
        for cert in CertificateDer::pem_slice_iter(extra_root_pem) {
            let cert = cert.map_err(|e| format!("bad root certificate: {e}"))?;
            roots.add(cert).map_err(|e| format!("bad root certificate: {e}"))?;
            added += 1;
        }
        if added == 0 {
            return Err("bad root certificate: no certificate found in the PEM".into());
        }
    }
    let mut cfg = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS setup failed: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}
