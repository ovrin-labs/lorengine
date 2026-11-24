#!/usr/bin/env python3
"""Bounded process fixture for cancellation mechanics only; no model/semantic claim."""
import json,pathlib,sys,time,os
request=json.load(sys.stdin);root=pathlib.Path(sys.argv[1]);(root/'entered.json').write_text(json.dumps({'pid':os.getpid(),'texts':len(request['texts'])}));deadline=time.monotonic()+15
while not (root/'release').exists():
 if time.monotonic()>deadline:sys.exit(3)
 time.sleep(.01)
if (root/'fail').exists():sys.exit(7)
json.dump([[1.0]*request['dimensions'] for _ in request['texts']],sys.stdout)
