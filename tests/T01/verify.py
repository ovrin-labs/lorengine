"""Private T01 verification and identity receipt; no installation or live indexing."""
import hashlib,json,os,pathlib,subprocess
ROOT=pathlib.Path(__file__).resolve().parents[2];CAMPAIGN=ROOT.parents[2];EVIDENCE=CAMPAIGN/'artifacts/T01/evidence'
wrapper=str(CAMPAIGN/'tools/cargo-local')
env=dict(os.environ,CARGO_TARGET_DIR=str(ROOT.parent/'target'),CARGO_BUILD_JOBS='2')
checks=[]
for name,command in [('format',[wrapper,'fmt','--all','--','--check']),('preflight',['python3',str(CAMPAIGN/'tools/preflight.py'),'--wave','1']),('build',[wrapper,'build','--offline','--locked','--all-targets']),('tests',[wrapper,'test','--offline','--locked','--all-targets'])]:
 p=subprocess.run(command,cwd=ROOT,env=env,capture_output=True,text=True)
 (EVIDENCE/(name+'.log')).write_text(p.stdout+p.stderr)
 checks.append({'name':name,'command':command,'cwd':str(ROOT),'environment':{k:env[k] for k in ['CARGO_TARGET_DIR','CARGO_BUILD_JOBS']},'exit_code':p.returncode})
 if p.returncode:(EVIDENCE/'checks.json').write_text(json.dumps(checks,indent=2)+'\n');raise SystemExit(p.returncode)
manifest=json.loads((ROOT/'tests/T01/fixtures/acceptance/manifest.json').read_text())
for r in manifest['records']:
 p=ROOT/'tests/T01/fixtures/acceptance'/r['path'];assert hashlib.sha256(p.read_bytes()).hexdigest()==r['sha256']
checks.append({'name':'acceptance-custody','records':len(manifest['records']),'bytes':sum(r['bytes'] for r in manifest['records']),'sha256_matches':True,'original_bytes_verified':False})
(EVIDENCE/'checks.json').write_text(json.dumps(checks,indent=2)+'\n')
def snap(root):return {str(p.relative_to(root)):hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(root.rglob('*')) if p.is_file() and '.git' not in p.parts}
files=snap(ROOT);baseline=pathlib.Path(json.loads((CAMPAIGN/'campaign.json').read_text())['baseline']);base=snap(baseline)
changed=sorted(p for p,h in files.items() if base.get(p)!=h)
assert not set(base)-set(files),'baseline deletion'
allowed=['src/','docs/contracts/','tests/T01/']
assert all(p in ['Cargo.toml','Cargo.lock','lorengine.toml.example'] or any(p.startswith(a) for a in allowed) for p in changed)
identity={'candidate':str(ROOT),'candidate_files_sha256':files,'baseline':str(baseline),'changed_files':changed,'removed_files':[],'binary_sha256':{name:hashlib.sha256((ROOT.parent/'target/debug'/name).read_bytes()).hexdigest() for name in ['lorengine','lorengd','lorengine-mcp']},'version':'0.2.0-alpha.1','build_profile':'dev','runtime':'only private component daemons; no installed TUI or real semantic model','installed':False,'integrated':False,'accepted_whole_outcomes':False}
(EVIDENCE/'identities.json').write_text(json.dumps(identity,indent=2)+'\n')
print(json.dumps({'checks':len(checks),'all_exit_codes':0,'changed_files':len(changed),'baseline_deletions':0,'binary_names':list(identity['binary_sha256'])}))
