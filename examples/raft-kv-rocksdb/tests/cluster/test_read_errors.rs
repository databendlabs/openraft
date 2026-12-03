use app_http::Client;
use openraft::type_config::TypeConfigExt;
use raft_kv_rocksdb::TypeConfig;

use crate::node::Node;
use crate::node::TIMEOUT;

/// A read of a missing key succeeds with no value, and a read that the state-machine worker
/// cannot serve, because Raft stopped, gets a server error instead of a dropped connection.
#[test]
fn test_read_after_raft_stopped() -> anyhow::Result<()> {
    const PORT_BASE: u16 = 45000;
    TypeConfig::run(async {
        let node = Node::new(1, PORT_BASE).await?;
        node.initialize().await?;
        let key = "missing".to_string();

        tracing::info!(
            key,
            "Read a key that was never written through both read routes of node 1"
        );
        {
            let client = Client::<TypeConfig>::new(1, node.api_addr().to_string());
            let local = client.read(&key).await?;
            assert_eq!(None, local.value);
            let linearizable = client.linearizable_read(&key).await??;
            assert_eq!(None, linearizable.value);
        }

        tracing::info!(
            api_addr = node.api_addr(),
            "Stop Raft on node 1 while its HTTP server keeps serving"
        );
        node.raft().shutdown().await?;

        tracing::info!("Both read routes answer 500 with the error that stopped Raft");
        {
            let http = reqwest::Client::builder().no_proxy().build()?;
            for route in ["read", "linearizable_read"] {
                let url = format!("http://{}/{route}", node.api_addr());
                let response = http.post(url).json(&key).timeout(TIMEOUT).send().await?;
                let status = response.status();
                let body = response.text().await?;
                assert_eq!(reqwest::StatusCode::INTERNAL_SERVER_ERROR, status, "/{route}: {body}");
                assert_eq!("Raft stopped: raft stopped", body, "/{route}");
            }
        }

        node.cleanup().await?;
        Ok(())
    })
}
