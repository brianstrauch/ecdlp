#!/usr/bin/env python3
"""Build one specialized binary per supported curve from the same solver."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess

ROOT=Path(__file__).resolve().parents[1]

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cargo',default='cargo')
    parser.add_argument('--offline',action='store_true')
    parser.add_argument('--bits',nargs='+',type=int,choices=[36,52,64,80,96],default=[36,52,64,80,96])
    args=parser.parse_args()
    (ROOT/'bin').mkdir(exist_ok=True)
    for bits in args.bits:
        command=[args.cargo,'build','--release','--locked','--no-default-features','--features',f'curve{bits}']
        if args.offline: command.append('--offline')
        subprocess.run(command,cwd=ROOT,check=True)
        source=Path(os.environ.get('CARGO_TARGET_DIR',ROOT/'target'))/'release/ecdlp'
        temporary=ROOT/f'bin/ecdlp-{bits}.tmp'
        shutil.copy2(source,temporary)
        temporary.replace(ROOT/f'bin/ecdlp-{bits}')
        subprocess.run([str(ROOT/f'bin/ecdlp-{bits}'),'info'],check=True)

if __name__=='__main__': main()
