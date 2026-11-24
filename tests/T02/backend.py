#!/usr/bin/python3
"""Private protocol adversary. Not a model or semantic proof."""
import sys,json,time,os
mode=sys.argv[1]
if len(sys.argv)>2:
    with open(sys.argv[2], 'w') as f: json.dump([os.getpid()],f)
if mode=='blocked-input': time.sleep(10); sys.exit(0)
r=json.load(sys.stdin)
if mode=='hang': time.sleep(10)
elif mode=='overflow': sys.stdout.write('x'*200000)
elif mode=='stderr': sys.stderr.write('x'*200000)
elif mode=='unknown-field': print(json.dumps({'embeddings': [[1]*r['dimensions'] for _ in r['texts']], 'unexpected': True}))
elif mode=='malformed': print('{broken')
elif mode=='wrong-dim': print(json.dumps([[1,2] for _ in r['texts']]))
elif mode=='wrong-count': print('[]')
elif mode=='tiny': print(json.dumps([[1e-30,-2e-30]+[0]*(r['dimensions']-2) for _ in r['texts']]))
elif mode=='subnormal': print(json.dumps([[1.401298464324817e-45,-1.401298464324817e-45]+[0]*(r['dimensions']-2) for _ in r['texts']]))
elif mode=='zero': print(json.dumps([[0]*r['dimensions'] for _ in r['texts']]))
elif mode=='huge': print(json.dumps([[1e100]*r['dimensions'] for _ in r['texts']]))
elif mode=='exit': sys.stderr.write('fixture failure'); sys.exit(4)
elif mode=='descendant':
    pid=os.fork()
    if pid==0: time.sleep(10); os._exit(0)
    if len(sys.argv)>2:
        with open(sys.argv[2], 'w') as f: json.dump([os.getpid(),pid],f)
else: print(json.dumps({'embeddings': [[3,4]+[0]*(r['dimensions']-2) for _ in r['texts']]}))
