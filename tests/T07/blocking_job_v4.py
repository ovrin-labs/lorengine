#!/usr/bin/env python3
"""Bounded deterministic command backend for cancellation control evidence only."""
import json,pathlib,sys,time
request=json.load(sys.stdin);root=pathlib.Path(sys.argv[1]);(root/'entered.json').write_text(json.dumps({'pid':__import__('os').getpid(),'texts':len(request['texts'])}))
with (root/'calls.txt').open('a') as f:f.write('batch\n')
deadline=time.monotonic()+5
while not (root/'release').exists():
 if time.monotonic()>deadline:sys.exit(3)
 time.sleep(.005)
if (root/"fail").exists(): sys.exit(7)
json.dump([[1.0]*request['dimensions'] for _ in request['texts']],sys.stdout)
