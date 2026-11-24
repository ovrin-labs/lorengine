"""Capture an actual frozen-baseline generation using only private hashing state."""
import hashlib,json,os,pathlib,shutil,subprocess,tempfile,time
ROOT=pathlib.Path(__file__).resolve().parents[2]
WORK=ROOT.parent
EVIDENCE=WORK.parents[1]/'artifacts/T01/evidence'
bins=WORK/'target/debug'
with tempfile.TemporaryDirectory(prefix='baseline-',dir=WORK) as tmp:
 root=pathlib.Path(tmp); (root/'src').mkdir();(root/'.lorengine').mkdir()
 (root/'src/lib.rs').write_bytes((ROOT/'src/types.rs').read_bytes())
 (root/'.lorengine.toml').write_text('[corpus]\nroots=["src"]\n[embedding]\nbackend="hashing"\ndimensions=64\n')
 (root/'.lorengine/service-state.json').write_text('{"locked":false,"reason":"private compatibility capture","source":"project"}')
 env=dict(os.environ,LORENGINE_CONFIG=str(root/'.lorengine.toml'))
 commands=[]
 with (EVIDENCE/'baseline-daemon.log').open('w') as log:
  daemon=subprocess.Popen([str(bins/'lorengd'),'--project',str(root)],env=env,stdout=log,stderr=log)
  try:
   for _ in range(100):
    if (root/'.lorengine/lorengd.sock').exists():break
    if daemon.poll() is not None:raise RuntimeError('private daemon exited')
    time.sleep(.05)
   for args in [['sync'],['status'],['query','Source corpus','--json'],['stop-daemon']]:
    cmd=[str(bins/'lorengine'),'--project',str(root),*args]
    p=subprocess.run(cmd,env=env,capture_output=True,text=True,timeout=15)
    commands.append({'command':cmd,'exit_code':p.returncode,'stdout':p.stdout,'stderr':p.stderr})
    if p.returncode:raise RuntimeError(p.stderr)
   daemon.wait(timeout=10)
   dest=ROOT/'tests/T01/fixtures/legacy-index';shutil.copytree(root/'.lorengine/index',dest)
   (dest/'mutation.lock').unlink(missing_ok=True)
   shutil.copy2(root/'.lorengine.toml',ROOT/'tests/T01/fixtures/legacy-config.toml')
  finally:
   if daemon.poll() is None:daemon.terminate();daemon.wait(timeout=10)
 (EVIDENCE/'baseline-generation-capture.json').write_text(json.dumps({'commands':commands,'binary_sha256':{p.name:hashlib.sha256(p.read_bytes()).hexdigest() for p in [bins/'lorengine',bins/'lorengd']},'daemon_exit':daemon.returncode},indent=2)+'\n')
