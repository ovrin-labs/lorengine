"""Bind locally rebuilt release binaries to exact composed Rust sources."""
import pathlib,hashlib,json,shutil
c=pathlib.Path(__file__).resolve().parents[2];r=c.parents[2];(c/'bin').mkdir(exist_ok=True);binaries={}
for n in ['lorengine','lorengine-tui','lorengd','lorengine-mcp']:
 src=c.parent/'target/release'/n;dst=c/'bin'/n;shutil.copy2(src,dst);binaries[n]=dict(sha256=hashlib.sha256(dst.read_bytes()).hexdigest(),built_from=str(src))
files={str(p.relative_to(c)):hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(c.rglob('*')) if p.is_file() and (str(p.relative_to(c)).startswith('src/') or p.name in ['Cargo.toml','Cargo.lock'])}
source=hashlib.sha256(json.dumps(files,sort_keys=True).encode()).hexdigest();rid='0.2.0-alpha.1-standalone-20261001-t07-'+source[:12]
m=dict(release_id=rid,product_version='0.2.0-alpha.1',source_identity_sha256=source,source_files=files,binaries=binaries,build_command='CARGO_TARGET_DIR='+str(c.parent/'target')+' CARGO_BUILD_JOBS=2 '+str(r/'tools/cargo-local')+' build --offline --locked --release --bins',semantic_acceptance='insufficient: selected sentence model/adapter unavailable')
(c/'packaging/release-manifest.json').write_text(json.dumps(m,indent=2)+'\n');print(rid)
