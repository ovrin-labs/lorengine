"""Control-flow regression only; these constant vectors prove no semantic quality."""
import json,pathlib,sys
calls=pathlib.Path(sys.argv[1])
with calls.open('a') as f: f.write('invoked\n')
request=json.load(sys.stdin)
if calls.with_name('fail').exists():
    sys.exit(3)
json.dump([[1.0]+[0.0]*(request['dimensions']-1) for _ in request['texts']],sys.stdout)
