//! The key exchange a node's connections agree on: X25519MLKEM768 or none
//! (`components/mee-pdn/data-layer/node-assembly/spec.md`).

use std::sync::Arc;

use anyhow::{Context as _, Result};
use data_layer::BUILT_IN_ALPNS;
use iroh::{endpoint::presets, tls::default_provider, Endpoint, RelayMode};
use rustls::NamedGroup;
use test_utils::memory_node;

/// An endpoint outside the data layer whose key exchange groups are those
/// `keep` accepts, answering every ALPN a node dials.
async fn endpoint_with(keep: fn(NamedGroup) -> bool) -> Result<Endpoint> {
    let mut provider = Arc::unwrap_or_clone(default_provider());
    provider.kx_groups.retain(|group| keep(group.name()));
    assert_ne!(provider.kx_groups.len(), 0, "the endpoint offers no group");
    let endpoint = Endpoint::builder(presets::Minimal)
        .crypto_provider(Arc::new(provider))
        .relay_mode(RelayMode::Disabled)
        .alpns(BUILT_IN_ALPNS.iter().map(|alpn| alpn.to_vec()).collect())
        .bind_addr("127.0.0.1:0")?
        .bind()
        .await?;
    let accepting = endpoint.clone();
    tokio::spawn(async move {
        while let Some(incoming) = accepting.accept().await {
            tokio::spawn(async move {
                if let Ok(connection) = incoming.await {
                    connection.closed().await;
                }
            });
        }
    });
    Ok(endpoint)
}

fn is_hybrid(group: NamedGroup) -> bool {
    group == NamedGroup::X25519MLKEM768
}

fn is_classical(group: NamedGroup) -> bool {
    !is_hybrid(group)
}

/// A peer that offers the post-quantum key exchange connects to a node and is
/// reached by it. Denied: a peer that offers only elliptic curves, in both
/// directions.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_post_quantum_key_exchange_connects() -> Result<()> {
    let [alpn, ..] = BUILT_IN_ALPNS;
    let node = memory_node().await?;
    let dial = node.dial_handle();
    let hybrid = endpoint_with(is_hybrid).await?;
    let classical = endpoint_with(is_classical).await?;

    hybrid
        .connect(dial.addr(), alpn)
        .await
        .context("a hybrid peer dials the node")?;
    dial.connect(hybrid.addr(), alpn)
        .await
        .context("the node dials a hybrid peer")?;

    // Denied (classical), told apart from a dial that timed out.
    let inbound = classical
        .connect(dial.addr(), alpn)
        .await
        .err()
        .context("a classical peer connected to the node")?;
    let inbound = format!("{:#}", anyhow::Error::from(inbound));
    assert!(inbound.contains("handshake failed"), "{inbound}");
    let outbound = dial
        .connect(classical.addr(), alpn)
        .await
        .err()
        .context("the node connected to a classical peer")?;
    let outbound = format!("{outbound:#}");
    assert!(outbound.contains("handshake failed"), "{outbound}");

    hybrid.close().await;
    classical.close().await;
    node.shutdown().await?;
    Ok(())
}
