use std::collections::BTreeMap;
use std::path::Path;
use lorengine::config::{Config, MIN_RETAIN_GENERATIONS};
use lorengine::engine::Engine;
use lorengine::service_state;
use lorengine::store::Store;

fn snapshot(root: &Path) -> BTreeMap<String,String> {
    fn walk(root: &Path,p: &Path,out: &mut BTreeMap<String,String>) {
        for e in std::fs::read_dir(p).unwrap() { let p=e.unwrap().path();if p.is_dir() {walk(root,&p,out);} else {out.insert(p.strip_prefix(root).unwrap().display().to_string(),blake3::hash(&std::fs::read(p).unwrap()).to_hex().to_string());} }
    }
    let mut out=BTreeMap::new();walk(root,root,&mut out);out
}
#[test]
fn admitted_floor_bounds_direct_store_preview_apply_and_existing_small_corpus() {
    for count in [2usize,9] {
        for requested in [0usize,1,2,3,8] {
            let root=tempfile::Builder::new().prefix("retention-boundary-")
                .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(4).unwrap()).unwrap();
            std::fs::create_dir(root.path().join("notes")).unwrap();
            let source=root.path().join("notes/intent.md");std::fs::write(&source,"# Intent\nPreserve source originals.\n").unwrap();
            let original=std::fs::read(&source).unwrap();service_state::unlock(root.path()).unwrap();
            let mut config=Config::default();config.corpus.roots=vec!["notes".into()];config.embedding.dimensions=64;
            config.maintenance.retain_generations=requested;
            let engine=Engine::open(root.path(),config).unwrap();for _ in 0..count {engine.sync().unwrap();}drop(engine);
            let store=Store::new(root.path());let active=store.active_generation_id().unwrap().unwrap();
            let before=snapshot(store.root());
            let plan=store.plan_prune(requested,0,&[],false).unwrap();
            assert_eq!(snapshot(store.root()),before,"preview mutated index");
            assert!(!plan.will_write);assert!(!plan.candidates.contains(&active));
            let required=requested.max(MIN_RETAIN_GENERATIONS).min(count);
            if count-plan.candidates.len()<required {
                let after=snapshot(store.root());assert_eq!(before,after);
                let retained=root.keep();
                let observed=serde_json::json!({"requested":requested,"existing_generations":count,"required_survivors":required,"observed_survivors":count-plan.candidates.len(),"plan":plan,"index_hashes_before":before,"index_hashes_after":after,"unchanged":true});
                std::fs::write(retained.join("floor-failure-snapshot.json"),serde_json::to_vec_pretty(&observed).unwrap()).unwrap();
                panic!("requested={requested}, count={count}: preview violates hard floor {MIN_RETAIN_GENERATIONS}; observed survivors {}; failure bytes preserved at {}",count-plan.candidates.len(),retained.display());
            }
            if count>=3 && !plan.candidates.is_empty() {
                let mut unsafe_plan=plan.clone();let mut ids=store.generation_ids().unwrap();ids.retain(|id|id!=&active);ids.sort();
                unsafe_plan.candidates=ids;unsafe_plan.protected_generations=vec![active.clone()];
                let mut pairs=unsafe_plan.candidates.iter().map(|id| {
                    let bytes=std::fs::read(store.root().join("generations").join(id).join("manifest.json")).unwrap();
                    format!("{}\0{}",id,blake3::hash(&bytes).to_hex())
                }).collect::<Vec<_>>();pairs.sort();unsafe_plan.candidate_digest=blake3::hash(pairs.join("\n").as_bytes()).to_hex().to_string();
                assert_eq!(store.apply_prune(&unsafe_plan,requested,0,&[],false).unwrap_err().public_class(),"invalid_input");
                assert_eq!(snapshot(store.root()),before,"floor-violating apply changed data");
            }
            let receipt=store.apply_prune(&plan,requested,0,&[],false).unwrap();assert!(receipt.completed);
            assert!(store.generation_ids().unwrap().len()>=required);
            assert_eq!(store.active_generation_id().unwrap().as_deref(),Some(active.as_str()));
            assert_eq!(std::fs::read(source).unwrap(),original);
        }
    }
}
