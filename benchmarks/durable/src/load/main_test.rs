use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use bytes::Bytes;
use http_body_util::BodyExt;
use http_body_util::Full;
use hyper::Request;
use hyper::Response;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::net::TcpListener;

use super::*;
use crate::acknowledged::Acknowledgement;

/// What the mock nodes of one test share: each key's newest value, as every caught-up node holds
/// it, and the last log index. With `stale_reads`, every read finds no value.
#[derive(Clone, Default)]
struct Cluster {
    values: Arc<Mutex<HashMap<String, Value>>>,
    index: Arc<AtomicU64>,
    stale_reads: bool,
}

impl Cluster {
    /// The reply to a `Set`: the value it set, with the next index as its version.
    fn write(&self, id: u64, body: &[u8]) -> Value {
        let write: Value = serde_json::from_slice(body).unwrap();
        let mut values = self.values.lock().unwrap();
        let next = self.index.fetch_add(1, Ordering::SeqCst) + 1;
        let value = json!({"version": next, "value": write["Set"]["value"]});
        values.insert(write["Set"]["key"].as_str().unwrap().to_string(), value.clone());
        json!({"Ok": {"log_id": {"leader_id": {"term": 1, "node_id": id}, "index": next},
            "data": {"value": value}, "membership": null}})
    }

    fn read(&self, body: &[u8]) -> Value {
        let key: String = serde_json::from_slice(body).unwrap();
        let value = match self.stale_reads {
            true => Value::Null,
            false => self.values.lock().unwrap().get(&key).cloned().unwrap_or(Value::Null),
        };
        json!({"Ok": {"value": value}})
    }
}

/// Serve `/metrics` naming `leader` as the leader, `/follower_read`, and, if this node is
/// `leader`, `/write` and `/linearizable_read`, which a follower refuses.
async fn node(listener: TcpListener, id: u64, leader: u64, cluster: Cluster) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let cluster = cluster.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request: Request<Incoming>| {
                let cluster = cluster.clone();
                async move {
                    let path = request.uri().path().to_string();
                    let body = request.into_body().collect().await.unwrap().to_bytes();
                    let reply = match path.as_str() {
                        "/metrics" => {
                            let state = if id == leader { "Leader" } else { "Follower" };
                            json!({"Ok": {"id": id, "current_leader": leader, "state": state}})
                        }
                        "/follower_read" => cluster.read(&body),
                        _ if id != leader => json!({"Err": {"APIError": {"ForwardToLeader": {"leader_id": leader}}}}),
                        "/linearizable_read" => cluster.read(&body),
                        _ => cluster.write(id, &body),
                    };
                    Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(reply.to_string()))))
                }
            });
            http1::Builder::new().serve_connection(TokioIo::new(stream), service).await.ok();
        });
    }
}

/// Start a mock node for each of `ids`, sharing `cluster`, with `leader` as the leader; return
/// their `--node` options.
async fn nodes(ids: &[u64], leader: u64, cluster: Cluster) -> io::Result<Vec<String>> {
    let mut nodes = Vec::new();
    for &id in ids {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        nodes.push(format!("{id}={}", listener.local_addr()?));
        tokio::spawn(node(listener, id, leader, cluster.clone()));
    }
    Ok(nodes)
}

/// The options of a run of 400 writes/s for 0.1 s warmup and 0.5 s measured that keeps every
/// operation's history, sent first to `leader_id`. The queue fits all 240 arrivals per kind,
/// and the generous drain and request timeout let admitted operations finish on a busy runner.
fn short_run(nodes: &[String], leader_id: u64) -> Options {
    let mut args = vec!["bench-durable-load".to_string()];
    for node in nodes {
        args.extend(["--node".to_string(), node.clone()]);
    }
    let leader_id = leader_id.to_string();
    let origin = clock::monotonic_ns().to_string();
    let rest = [
        "--leader-id",
        &leader_id,
        "--origin-ns",
        &origin,
        "--write-rate",
        "400",
        "--clients",
        "4",
        "--warmup",
        "0.1",
        "--seconds",
        "0.5",
        "--drain",
        "5",
        "--request-timeout",
        "5",
        "--queue-capacity",
        "256",
        "--keys",
        "8",
        "--payload-bytes",
        "4",
        "--hot-key-percent",
        "0",
        "--seed",
        "1",
        "--run-id",
        "t",
        "--history-every",
        "1",
        "--history-capacity",
        "1000",
        "--output",
        "/dev/null",
    ];
    args.extend(rest.map(str::to_string));
    Options::parse_from(args)
}

/// The kept events of `kind`.
fn events<'a>(report: &'a serde_json::Value, kind: &str) -> Vec<&'a serde_json::Value> {
    report["events"].as_array().unwrap().iter().filter(|event| event["kind"] == kind).collect()
}

/// Check the measured outcomes of `short_run` and return the number of successes including
/// warmup. A busy runner can miss arrivals at the end of the window; if any measured arrival
/// completed, the generator offered every warmup arrival before the window ended.
fn assert_short_run_completions(stats: &Value) -> u64 {
    let outcomes = &stats["outcomes"];
    assert_eq!(200, outcomes["offered"]);
    let completed = outcomes["completed"].as_u64().unwrap_or(0);
    let missed = outcomes["missed"].as_u64().unwrap_or(0);
    assert!(completed > 0, "no measured operation completed: {outcomes}");
    assert_eq!(200, completed + missed, "unexpected outcomes: {outcomes}");
    assert_eq!(completed, outcomes["admitted"]);
    assert_eq!(completed, stats["latency"]["count"]);
    40 + completed
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_run_accounts_every_write_in_its_window() -> io::Result<()> {
    let nodes = nodes(&[1], 1, Cluster::default()).await?;

    tracing::info!("run 400 writes/s for 0.1 s warmup and 0.5 s measured, keeping every write's history");
    let options = short_run(&nodes, 1);
    let workload = Arc::new(workload(&options)?);
    let outcome = workload.clone().run().await?;
    let report = report(outcome, &workload, options.history_capacity);

    tracing::info!("account for all 200 measured writes and check the history of every completed write");
    {
        let writes = &report["stats"]["write"];
        let completed = assert_short_run_completions(writes);
        assert_eq!(json!({}), report["stats"]["read"]["outcomes"], "no reads were sent");
        let events = events(&report, "write");
        assert_eq!(completed, events.len() as u64, "warmup writes are kept too");
        assert_eq!(8, report["acknowledged"].as_object().unwrap().len());
        assert_eq!(0, writes["oracle_error_count"]);
        for event in events {
            assert_eq!("completed", event["outcome"]);
            assert!(event["completed_ns"].as_u64() >= event["attempt_invoked_ns"].as_u64());
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_write_finds_the_leader_and_the_rest_follow() -> io::Result<()> {
    let nodes = nodes(&[1, 2], 2, Cluster::default()).await?;

    tracing::info!("start the run at node 1, a follower that names node 2 as the leader");
    let options = short_run(&nodes, 1);
    let workload = Arc::new(workload(&options)?);
    let outcome = workload.clone().run().await?;
    let report = report(outcome, &workload, options.history_capacity);

    tracing::info!("every admitted write completed on node 2 after the first failures found it");
    {
        let completed_count = assert_short_run_completions(&report["stats"]["write"]);
        assert_eq!(2, report["leader"]);
        let events = events(&report, "write");
        let refused: Vec<_> = events.iter().filter(|event| event["outcome"] == "uncertain").collect();
        assert!(
            !refused.is_empty() && refused.len() <= 4,
            "at most one refusal per worker: {}",
            refused.len()
        );
        assert!(refused.iter().all(|event| event["target"] == 1 && event.get("leader_discovery_error").is_none()));
        let completed = events.iter().filter(|event| event["outcome"] == "completed");
        assert_eq!(completed_count, completed.clone().count() as u64);
        assert!(completed.into_iter().all(|event| event["target"] == 2));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_see_the_writes_acknowledged_before_them() -> io::Result<()> {
    let nodes = nodes(&[1, 2], 1, Cluster::default()).await?;

    for (follower, target, path) in [(None, 1, "/linearizable_read"), (Some(2), 2, "/follower_read")] {
        tracing::info!("send 400 writes/s and 400 reads/s, the reads to node {target}'s {path}");
        let mut options = short_run(&nodes, 1);
        options.read_rate = 400.0;
        options.read_clients = 4;
        options.read_on_follower = follower;
        let workload = Arc::new(workload(&options)?);
        let outcome = workload.clone().run().await?;
        let report = report(outcome, &workload, options.history_capacity);

        tracing::info!("every admitted read completed on node {target} and passed the check");
        {
            let reads = &report["stats"]["read"];
            let completed = assert_short_run_completions(reads);
            assert_eq!(0, reads["oracle_error_count"]);
            assert_short_run_completions(&report["stats"]["write"]);
            assert_eq!(json!({"submitted": completed, "retry_attempts": 0}), reads["attempts"]);
            let events = events(&report, "read");
            assert_eq!(completed, events.len() as u64);
            assert!(events.iter().all(|event| event["target"] == target && event["outcome"] == "completed"));
            assert!(
                events.iter().any(|event| event["required_version"].as_u64() > Some(0)),
                "reads sent after a write of their key was acknowledged"
            );
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_older_than_an_acknowledged_write_is_an_oracle_error() -> io::Result<()> {
    let cluster = Cluster {
        stale_reads: true,
        ..Cluster::default()
    };
    let nodes = nodes(&[1], 1, cluster).await?;

    tracing::info!("send 400 writes/s and 400 reads/s to a node whose reads find no value");
    let mut options = short_run(&nodes, 1);
    options.read_rate = 400.0;
    options.read_clients = 4;
    let workload = Arc::new(workload(&options)?);
    let outcome = workload.clone().run().await?;
    let report = report(outcome, &workload, options.history_capacity);

    tracing::info!("the reads after the first acknowledgement of their key failed the check; the writes passed");
    {
        assert!(report["stats"]["read"]["oracle_error_count"].as_u64() > Some(0));
        assert_eq!(0, report["stats"]["write"]["oracle_error_count"]);
        let violation = events(&report, "read").into_iter().find(|event| event["outcome"] == "oracle_violation");
        let error = violation.unwrap()["error"].as_str().unwrap();
        assert!(error.contains("read 0 behind acknowledged"), "{error}");
    }
    Ok(())
}

#[test]
fn a_run_needs_a_rate_clients_for_each_rate_and_a_known_follower() {
    let nodes = ["1=127.0.0.1:9".to_string(), "2=127.0.0.1:10".to_string()];
    let with = |change: &dyn Fn(&mut Options)| {
        let mut options = short_run(&nodes, 1);
        change(&mut options);
        workload(&options).map(|_| ())
    };
    assert!(with(&|_| {}).is_ok());
    assert!(
        with(&|options| {
            options.write_rate = 0.0;
            options.read_rate = 10.0;
            options.read_clients = 1;
            options.read_on_follower = Some(2);
        })
        .is_ok(),
        "reads alone, on a follower"
    );
    assert!(with(&|options| options.write_rate = 0.0).is_err(), "no rate");
    assert!(
        with(&|options| options.read_rate = 10.0).is_err(),
        "reads without clients"
    );
    assert!(with(&|options| options.write_rate = f64::INFINITY).is_err());
    assert!(
        with(&|options| {
            options.read_rate = 10.0;
            options.read_clients = 1;
            options.read_on_follower = Some(3);
        })
        .is_err(),
        "a follower that is not a node"
    );
}

#[test]
fn the_report_keeps_the_newest_events_of_both_kinds() -> io::Result<()> {
    let workload = workload(&short_run(&["1=127.0.0.1:9".to_string()], 1))?;
    let mut writes = Produced::default();
    for at in [30u64, 10] {
        writes.stats.events.push(json!({"kind": "write", "attempt_invoked_ns": at}));
    }
    let mut reads = Produced {
        peak_queue: 2,
        ..Produced::default()
    };
    reads.stats.events.push(json!({"kind": "read", "attempt_invoked_ns": 20}));
    workload.acknowledged.acknowledge(3, Acknowledgement {
        version: 2,
        operation: 5,
    });
    let outcome = Outcome {
        writes,
        reads,
        started_ns: 0,
        generator_late: false,
    };
    let report = report(outcome, &workload, 2);

    assert_eq!(
        json!([{"kind": "read", "attempt_invoked_ns": 20}, {"kind": "write", "attempt_invoked_ns": 30}]),
        report["events"]
    );
    assert_eq!(1, report["events_dropped"]);
    assert_eq!(json!({"write": 0, "read": 2}), report["peak_queue"]);
    assert_eq!(json!({"bench/t/3": [2, "t:5:xxxx", 5]}), report["acknowledged"]);
    Ok(())
}
