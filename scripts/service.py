#!/usr/bin/env python3
"""Install and manage a per-user launchd runner with a private runtime directory."""
import argparse
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys

ROOT=Path(__file__).resolve().parents[1]
LABEL='com.brianstrauch.ecdlp'
RUNTIME=Path.home()/'Library/Application Support/ecdlp'
PLIST=Path.home()/'Library/LaunchAgents'/f'{LABEL}.plist'
DOMAIN=f'gui/{os.getuid()}'

def launch(*args,check=True):
    return subprocess.run(['/bin/launchctl',*args],check=check,capture_output=True,text=True)

def install(args):
    marker=RUNTIME/'runtime.json'
    if RUNTIME.exists() and not marker.exists(): raise RuntimeError(f'Refusing to replace an unrecognized directory: {RUNTIME}')
    for bits in [36,52,64,80,96]:
        binary=ROOT/f'bin/ecdlp-{bits}'
        info=json.loads(subprocess.check_output([str(binary),'info'],text=True))
        if info['curveId']!=f'ecdlp-{bits}': raise RuntimeError('Build all five correct binaries before installing')
    # Stop an earlier installation before replacing executable code; preserve its state.
    launch('bootout',f'{DOMAIN}/{LABEL}',check=False)
    for name in ['bin','scripts','logs','state']: (RUNTIME/name).mkdir(parents=True,exist_ok=True)
    os.chmod(RUNTIME,0o700);os.chmod(RUNTIME/'state',0o700)
    files=['curves.json',*[f'bin/ecdlp-{b}' for b in [36,52,64,80,96]],'scripts/client.py','scripts/run.py','scripts/timing.py']
    for name in files:
        target=RUNTIME/name;temporary=target.with_name(target.name+'.installing')
        shutil.copy2(ROOT/name,temporary);temporary.replace(target)
    # First installation imports current puzzle state only. Legacy backups stay in the checkout.
    for source in (ROOT/'state').glob('ecdlp-*/*'):
        if not source.is_dir() or not source.name.isdigit(): continue
        target=RUNTIME/'state'/source.parent.name/source.name
        if not target.exists(): shutil.copytree(source,target)
    for path in (RUNTIME/'state').rglob('*'):
        os.chmod(path,0o700 if path.is_dir() else 0o600)
    marker.write_text(json.dumps({'repository':args.repo,'source_checkout':str(ROOT),'handle':args.handle},indent=2)+'\n')
    command=[sys.executable,str(RUNTIME/'scripts/run.py'),'--watch','--state',str(RUNTIME/'state'),
             '--handle',args.handle,'--repo',args.repo]
    if args.submit: command.append('--submit')
    specification={'Label':LABEL,'ProgramArguments':command,'WorkingDirectory':str(RUNTIME),
                   'RunAtLoad':True,'KeepAlive':True,'ThrottleInterval':60,'ExitTimeOut':60,
                   'StandardOutPath':str(RUNTIME/'logs/runner.log'),
                   'StandardErrorPath':str(RUNTIME/'logs/errors.log'),
                   'EnvironmentVariables':{'PYTHONDONTWRITEBYTECODE':'1','PYTHONUNBUFFERED':'1'}}
    PLIST.parent.mkdir(parents=True,exist_ok=True)
    temporary=PLIST.with_suffix('.plist.tmp')
    with temporary.open('wb') as stream: plistlib.dump(specification,stream)
    temporary.replace(PLIST)
    launch('enable',f'{DOMAIN}/{LABEL}')
    result=launch('bootstrap',DOMAIN,str(PLIST),check=False)
    if result.returncode: raise RuntimeError(result.stderr.strip())
    print(f'Installed {LABEL}\nRuntime: {RUNTIME}\nSubmissions enabled: {args.submit}')

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('command',choices=['install','status','stop','start'])
    parser.add_argument('--submit',action='store_true')
    parser.add_argument('--handle',default='brianstrauch')
    parser.add_argument('--repo',default='https://github.com/brianstrauch/ecdlp')
    args=parser.parse_args()
    if args.command=='install': install(args)
    elif args.command=='stop':
        result=launch('bootout',f'{DOMAIN}/{LABEL}',check=False)
        print(result.stderr.strip() if result.returncode else 'Stopped; saved state retained.')
    elif args.command=='start':
        result=launch('bootstrap',DOMAIN,str(PLIST),check=False)
        if result.returncode: raise RuntimeError(result.stderr.strip())
        print('Started.')
    else:
        result=launch('print',f'{DOMAIN}/{LABEL}',check=False)
        if result.returncode: print('Service is not loaded.')
        else:
            for line in result.stdout.splitlines():
                if any(token in line for token in ['state =','pid =','last exit code']): print(line.strip())
        path=RUNTIME/'state/status.json'
        if path.exists(): print(path.read_text())

if __name__=='__main__':
    try: main()
    except Exception as error: print(f'Error: {error}',file=sys.stderr);sys.exit(1)
