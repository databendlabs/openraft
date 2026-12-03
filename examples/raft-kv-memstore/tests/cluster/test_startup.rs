use std::io;
use std::time::Duration;

use openraft::Config;
use openraft::type_config::TypeConfigExt;
use raft_kv_memstore::TypeConfig;
use raft_kv_memstore::example_config;
use raft_kv_memstore::start_example_raft_node_with_config;

use crate::util;

/// Distinct port range so this test never collides with the others run in parallel.
const PORT_BASE: u16 = 29000;

/// A caller's invalid `Config` fails startup with an error that names the setting, instead of
/// panicking the caller's task.
#[test]
fn test_invalid_config_returns_error() {
    TypeConfig::run(async {
        util::init_observability();

        tracing::info!("Start node 1 with heartbeat_interval 0, which Config::validate rejects");
        {
            let config = Config {
                heartbeat_interval: 0,
                ..example_config()
            };
            let start = start_example_raft_node_with_config(
                1,
                util::api_addr(PORT_BASE, 1),
                util::raft_addr(PORT_BASE, 1),
                config,
            );
            let res = TypeConfig::timeout(Duration::from_secs(10), start).await;

            let err = res.expect("startup must fail before either server runs").unwrap_err();
            assert_eq!(io::ErrorKind::InvalidInput, err.kind(), "{err}");
            assert!(err.to_string().contains("heartbeat_interval"), "{err}");
        }
    });
}
