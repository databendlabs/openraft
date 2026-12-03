use std::collections::BTreeSet;
use std::time::Duration;

use app_http::AddLearnerRequest;
use app_http::Client;
use openraft::errors::RPCError;
use openraft::type_config::TypeConfigExt;

use super::*;

const TIMEOUT: Duration = Duration::from_secs(10);

/// A route that calls Raft answers with a server error once Raft has stopped, so the client gets a
/// failure status rather than a dropped connection.
#[test]
fn raft_routes_answer_a_server_error_after_raft_stopped() {
    TypeConfig::run(async {
        let api_addr = "127.0.0.1:41001".to_string();
        let config = Config {
            enable_tick: false,
            enable_heartbeat: false,
            enable_elect: false,
            ..example_config()
        };
        let (raft, data) = new_raft_node(1, config).await.unwrap();
        let app = Arc::new(App {
            id: 1,
            api_addr: api_addr.clone(),
            raft_addr: "127.0.0.1:41101".to_string(),
            raft,
            data,
        });
        let http = tokio::spawn(new_http_server(app.clone()).run(api_addr.clone()));
        let ready = async {
            while tokio::net::TcpStream::connect(&api_addr).await.is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(TIMEOUT, ready).await.unwrap();

        tracing::info!("Stop Raft on node 1 while its HTTP server keeps serving {api_addr}");
        app.raft.shutdown().await.unwrap();

        tracing::info!("Every route that calls Raft answers 500 Internal Server Error");
        {
            let client = Client::<TypeConfig>::new(1, api_addr.clone());
            let learner = AddLearnerRequest {
                node_id: 2,
                api_addr: "127.0.0.1:41002".to_string(),
                raft_addr: "127.0.0.1:41102".to_string(),
            };
            let key = "key".to_string();
            let failures = [
                ("/init", client.init().await.unwrap_err()),
                (
                    "/write",
                    client.write(&types_kv::Request::set("key", "value")).await.unwrap_err(),
                ),
                ("/add-learner", client.add_learner(&learner).await.unwrap_err()),
                (
                    "/change-membership",
                    client.change_membership(&BTreeSet::from([1])).await.unwrap_err(),
                ),
                ("/get_linearizer", client.get_linearizer().await.unwrap_err()),
                ("/linearizable_read", client.linearizable_read(&key).await.unwrap_err()),
            ];
            for (route, error) in failures {
                let message = error.to_string();
                let server_error =
                    matches!(error, RPCError::Network(_)) && message.contains("500 Internal Server Error");
                assert!(server_error, "{route}: {message}");
            }
        }
        http.abort();
    });
}
