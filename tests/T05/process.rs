use lorengine::{
    store::Store,
    types::{CorpusKind, FileRecord},
};
use std::{collections::BTreeMap, path::Path, time::Duration};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let root = Path::new(&a[2]);
    let s = Store::new(root);
    match a[1].as_str() {
        "commit" => {
            let n: usize = a.get(3).map(|x| x.parse().unwrap()).unwrap_or(0);
            let files = (0..n)
                .map(|i| FileRecord {
                    path: format!("notes/{i}.md"),
                    size_bytes: 0,
                    modified_at_unix_ms: 0,
                    content_hash: "0".repeat(64),
                    chunk_ids: vec![],
                    corpus: CorpusKind::Project,
                })
                .collect();
            match s.commit(files, vec![], BTreeMap::new(), "private-test".into(), 8) {
                Ok(m) => println!("{}", serde_json::to_string(&m).unwrap()),
                Err(e) => {
                    println!("ERROR {} {}", e.public_class(), e);
                    std::process::exit(2)
                }
            }
        }
        "hold-writer" => {
            use fs2::FileExt;
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(s.root().join("mutation.lock"))
                .unwrap();
            f.try_lock_exclusive().unwrap();
            println!("READY");
            std::thread::sleep(Duration::from_secs(60));
        }
        "hold-reader" => {
            let g = if let Some(id) = a.get(3) {
                s.load(id).unwrap()
            } else {
                s.load_current().unwrap().unwrap()
            };
            println!("READY {}", g.manifest.generation_id);
            std::thread::sleep(Duration::from_secs(60));
            println!("{}", g.manifest.generation_id);
        }
        "preview" => println!(
            "{}",
            serde_json::to_string(&s.plan_prune(0, 0, &a[3..], false).unwrap()).unwrap()
        ),
        "apply" => {
            let plan = serde_json::from_slice(&std::fs::read(&a[3]).unwrap()).unwrap();
            match s.apply_prune(&plan, 0, 0, &a[4..], false) {
                Ok(r) => println!("{}", serde_json::to_string(&r).unwrap()),
                Err(e) => {
                    println!("ERROR {} {}", e.public_class(), e);
                    std::process::exit(2)
                }
            }
        }
        "freshness" => println!(
            "{}",
            serde_json::to_string(
                &s.observe_sources(a.get(3).map(String::as_str), 16, 65536)
                    .unwrap()
            )
            .unwrap()
        ),
        "index" => {
            let engine =
                lorengine::engine::Engine::open(root, lorengine::config::Config::default())
                    .unwrap();
            println!(
                "{}",
                serde_json::to_string(&engine.index_path(Path::new("notes")).unwrap()).unwrap()
            );
        }
        "observe" => println!(
            "{:?}",
            lorengine::client::inspect(root, &lorengine::config::Config::default())
        ),
        "serve" => {
            let mut config = lorengine::config::Config::default();
            config.daemon.worker_threads = 1;
            config.daemon.client_timeout_seconds = 2;
            config.maintenance.retain_generations = 0;
            config.maintenance.retain_younger_than_seconds = 0;
            let engine = lorengine::engine::Engine::open(root, config).unwrap();
            lorengine::daemon::run(std::sync::Arc::new(engine)).unwrap();
        }
        "ipc-preview" => {
            let socket = lorengine::config::Config::default().socket_path(root);
            let plan: lorengine::types::GenerationPrunePlan = lorengine::protocol::call(
                &socket,
                lorengine::protocol::RequestType::PlanPrune,
                &serde_json::json!({}),
                16777216,
                Duration::from_secs(4),
            )
            .unwrap();
            println!("{}", serde_json::to_string(&plan).unwrap());
        }
        "call" => {
            use lorengine::protocol::{self, RequestType};
            let sock = lorengine::config::Config::default().socket_path(root);
            let kind = match a[3].as_str() {
                "status" => RequestType::Status,
                "health" => RequestType::Health,
                "info" => RequestType::GenerationInfo,
                "shutdown" => RequestType::Shutdown,
                "preview" => RequestType::PlanPrune,
                "cancel" => RequestType::CancelJob,
                "apply-empty" | "apply-unbound" => RequestType::ApplyPrune,
                _ => panic!(),
            };
            let payload = if a[3] == "cancel" {
                serde_json::json!({"job_id":"unknown-test-job"})
            } else if a[3] == "apply-unbound" {
                serde_json::json!({"plan":{"schema_version":1,"plan_id":"unbound-test","active_generation_id":null,"candidates":[],"protected_generations":[],"candidate_digest":"0".repeat(64),"will_write":false,"blocked":false,"reasons":[]}})
            } else {
                serde_json::json!({})
            };
            let response: lorengine::Result<serde_json::Value> =
                protocol::call(&sock, kind, &payload, 16777216, Duration::from_secs(4));
            println!("{:?}", response);
        }
        "prune" => println!("{:?}", s.prune(0, 0, &[], false)),
        "status" => println!("{:?}", s.status()),
        _ => panic!("unknown mode"),
    }
}
