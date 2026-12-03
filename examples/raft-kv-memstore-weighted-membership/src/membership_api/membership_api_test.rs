use std::time::Duration;

use openraft::Config;
use openraft::errors::ChangeMembershipError;
use openraft::errors::MembershipError;
use reqwest::StatusCode;

use super::*;
use crate::example_config;
use crate::new_http_server;
use crate::new_raft_node;

const TIMEOUT: Duration = Duration::from_secs(10);

/// Send `req` as JSON to `path` of the node that serves `api_addr`.
async fn post<Req>(api_addr: &str, path: &str, req: &Req) -> reqwest::Response
where Req: Serialize {
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    http.post(format!("http://{api_addr}/{path}")).json(req).send().await.unwrap()
}

/// `/init` and `/change-membership` send the JSON of the API result for invalid weights and for a
/// successful change, and answer a server error once Raft has stopped, rather than dropping the
/// connection.
#[test]
fn membership_routes_answer_a_server_error_after_raft_stopped() {
    TypeConfig::run(async {
        let api_addr = "127.0.0.1:36101".to_string();
        let raft_addr = "127.0.0.1:37101".to_string();
        let config = Config {
            enable_tick: false,
            enable_heartbeat: false,
            enable_elect: false,
            ..example_config()
        };
        let (raft, data) = new_raft_node(1, config).await;
        let app = Arc::new(App::new(1, api_addr.clone(), raft_addr.clone(), raft, data));
        let http = tokio::spawn(new_http_server(app.clone()).run(api_addr.clone()));
        let ready = async {
            while tokio::net::TcpStream::connect(&api_addr).await.is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(TIMEOUT, ready).await.unwrap();

        tracing::info!("A weight of 0 makes /init on {api_addr} answer InvalidMembership");
        {
            let req = InitRequest {
                weights: BTreeMap::from([(1, 0)]),
                write_weight: 1,
                nodes: BTreeMap::new(),
            };
            let resp = post(&api_addr, "init", &req).await;
            assert_eq!(StatusCode::OK, resp.status());
            let res: Result<(), InitializeError<TypeConfig>> = resp.json().await.unwrap();
            let invalid = matches!(
                res,
                Err(InitializeError::InvalidMembership(MembershipError::UserDefined(_)))
            );
            assert!(invalid, "{res:?}");
        }

        tracing::info!("Initialize node 1 alone with weight 1, and wait until it applies its blank entry");
        {
            let req = InitRequest {
                weights: BTreeMap::from([(1, 1)]),
                write_weight: 1,
                nodes: BTreeMap::new(),
            };
            let resp = post(&api_addr, "init", &req).await;
            assert_eq!(StatusCode::OK, resp.status());
            let res: Result<(), InitializeError<TypeConfig>> = resp.json().await.unwrap();
            res.unwrap();

            let wait = app.raft.wait(Some(TIMEOUT));
            wait.applied_index_at_least(Some(1), "node 1 applies its blank entry").await.unwrap();
        }

        tracing::info!("A weight of 0 makes /change-membership answer a user-defined membership error");
        {
            let req = ChangeMembershipRequest {
                weights: BTreeMap::from([(1, 0)]),
                write_weight: None,
            };
            let resp = post(&api_addr, "change-membership", &req).await;
            assert_eq!(StatusCode::OK, resp.status());
            let res: Result<ClientWriteResponse<TypeConfig>, ClientWriteError<TypeConfig>> = resp.json().await.unwrap();
            let invalid = matches!(
                res,
                Err(ClientWriteError::ChangeMembershipError(
                    ChangeMembershipError::UserDefined(_)
                ))
            );
            assert!(invalid, "{res:?}");
        }

        tracing::info!("Give node 1 weight 2 and write weight 2 with /change-membership");
        {
            let req = ChangeMembershipRequest {
                weights: BTreeMap::from([(1, 2)]),
                write_weight: Some(2),
            };
            let resp = post(&api_addr, "change-membership", &req).await;
            assert_eq!(StatusCode::OK, resp.status());
            let res: Result<ClientWriteResponse<TypeConfig>, ClientWriteError<TypeConfig>> = resp.json().await.unwrap();
            let resp = res.unwrap();

            let nodes = BTreeMap::from([(1, NodeInfo::new(raft_addr.clone(), api_addr.clone()))]);
            let want = WeightedMembership::new(BTreeMap::from([(1, 2)]), 2, nodes).unwrap();
            assert_eq!(Some(&want), resp.membership.as_ref());
        }

        tracing::info!("Stop Raft on node 1 while its HTTP server keeps serving {api_addr}");
        app.raft.shutdown().await.unwrap();

        tracing::info!("/init and /change-membership answer 500 Internal Server Error");
        {
            let init = InitRequest {
                weights: BTreeMap::from([(1, 1)]),
                write_weight: 1,
                nodes: BTreeMap::new(),
            };
            let change = ChangeMembershipRequest {
                weights: BTreeMap::from([(1, 1)]),
                write_weight: Some(1),
            };
            let replies = [
                ("/init", post(&api_addr, "init", &init).await),
                (
                    "/change-membership",
                    post(&api_addr, "change-membership", &change).await,
                ),
            ];
            for (route, resp) in replies {
                assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, resp.status(), "{route}");
                let body = resp.text().await.unwrap();
                assert_eq!("Raft stopped: raft stopped", body, "{route}");
            }
        }
        http.abort();
    });
}
