#!/usr/bin/env python3
"""Run sequential GPU correctness suites, retaining machine-readable evidence."""
import hashlib
import json
from pathlib import Path
import subprocess
import time

ROOT=Path(__file__).resolve().parents[1]
def main():
    records=[]
    for bits in [36,52,64,80,96]:
        binary=ROOT/f'bin/ecdlp-{bits}'
        print('Validating',bits,flush=True)
        start=time.monotonic()
        p=subprocess.run([str(binary),'self-test'],capture_output=True,text=True,timeout=300)
        records.append(dict(bits=bits,seconds=time.monotonic()-start,exit_code=p.returncode,
                            stdout=p.stdout,stderr=p.stderr,binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest()))
        (ROOT/'benchmarks/validation.json').write_text(json.dumps(records,indent=2)+'\n')
        if p.returncode: raise RuntimeError(p.stdout+p.stderr)
        print('Passed',bits,flush=True)

if __name__=='__main__': main()
