//! The TLS setup behind every outgoing HTTPS request (updates, Mojang's services, port-pack downloads).
//!
//! ureq 2's own config uses rustls on ring, which has no post-quantum key exchange. This one uses
//! aws-lc-rs, whose default groups start with X25519MLKEM768 (the hybrid of X25519 and ML-KEM-768,
//! FIPS 203), so a server that speaks it gets a key exchange a quantum computer can't break later,
//! and one that doesn't still gets X25519. Build agents with [`agent_builder`]: `clippy.toml`
//! refuses ureq's own constructors, which would quietly fall back to ring.

use std::sync::{Arc, LazyLock};

/// A ureq agent builder on [`tls_config`]. Every agent in the workspace starts here.
#[allow(clippy::disallowed_methods)] // the one place ureq's own builder is allowed
pub fn agent_builder() -> ureq::AgentBuilder {
    ureq::AgentBuilder::new().tls_config(tls_config())
}

/// rustls on aws-lc-rs, TLS 1.2 and 1.3, trusting the Mozilla roots (what ureq's own config trusts).
pub fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs's default provider supports TLS 1.2 and 1.3")
        .with_root_certificates(roots)
        .with_no_client_auth();
        Arc::new(config)
    });
    CONFIG.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::NamedGroup;

    #[test]
    fn the_hybrid_post_quantum_group_is_offered_first() {
        let groups: Vec<NamedGroup> = tls_config()
            .crypto_provider()
            .kx_groups
            .iter()
            .map(|g| g.name())
            .collect();
        assert_eq!(groups.first(), Some(&NamedGroup::X25519MLKEM768));
        // Classical X25519 stays for servers without ML-KEM.
        assert!(groups.contains(&NamedGroup::X25519));
    }

    /// What Cloudflare saw negotiated, through ureq's built-in config (ring) and through ours.
    /// Needs the network: `cargo test -p horizon-https -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network"]
    fn cloudflare_sees_a_hybrid_post_quantum_key_exchange() {
        let kex = |agent: ureq::Agent| {
            let trace = agent
                .get("https://cloudflare.com/cdn-cgi/trace")
                .call()
                .expect("cloudflare answers")
                .into_string()
                .expect("a text trace");
            trace
                .lines()
                .find_map(|l| l.strip_prefix("kex="))
                .expect("the trace names the key exchange")
                .to_owned()
        };
        #[allow(clippy::disallowed_methods)] // the old config, for contrast
        let before = kex(ureq::AgentBuilder::new().build());
        let after = kex(agent_builder().build());
        println!("ureq's ring config: kex={before}\nhorizon-https:      kex={after}");
        assert_eq!(before, "X25519");
        assert_eq!(after, "X25519MLKEM768");
    }
}
