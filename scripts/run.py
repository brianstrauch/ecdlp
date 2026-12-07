#!/usr/bin/env python3
"""Solve daily prime challenges sequentially and durably submit verified proofs."""
import argparse
from datetime import datetime,timezone
import fcntl
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import threading
import time

from client import (API,ROOT,CURVES,HANDLE,REPOSITORY,ApiError,atomic_json,canonical,
                    make_payload,request,validate_challenge,validate_proof,validate_solution)
from timing import begin_worker_timing,finish_worker_timing,compute_milliseconds

def now(): return datetime.now(timezone.utc).isoformat()
def log(message): print(f'{now()} {message}',flush=True)
def read(path): return json.loads(Path(path).read_text())

def proof_entry(bundle):
    entry=dict(bundle['proof'])
    entry['round']=bundle['drand']['round']
    entry['publicKeyHex']=bundle['curve']['derivedPublicKey']['compressedHex']
    if entry['curveId']!=bundle['curve']['id'] or entry['canonicalMessage']!=canonical(entry['curveId'],entry['round'],entry['handle']).decode():
        raise ValueError('Proof bundle identity mismatch')
    return entry

def accept_proof(directory,challenge,proof_id,handle,repo,api=request,compute_ms=None):
    if type(proof_id) is not int or proof_id<=0: raise ValueError('Invalid accepted proof ID')
    bundle=api(f'/api/proof/{proof_id}/bundle')
    entry=proof_entry(bundle)
    if validate_proof(challenge,entry,handle,repo)!=proof_id: raise ValueError('Proof ID mismatch')
    if compute_ms is not None and entry.get('computeMsSelfReported')!=compute_ms:
        raise ValueError('Accepted proof compute time mismatch')
    receipt={'proof':entry,'proof_url':f'{API}/proof/{proof_id}','checked_at':now()}
    atomic_json(directory/'receipt.json',receipt)
    return receipt

def publish(directory,challenge,result,handle,repo,api=request):
    """Retry the saved payload; reconcile an accepted request after a lost response."""
    validate_solution(challenge,result)
    path=directory/'submission.json'
    if path.exists():
        pending=read(path)
        expected=make_payload(challenge,result,handle,repo,pending['attempt'],
                              compute_ms=pending['payload'].get('compute_ms'))
        if pending['payload']!=expected: raise ValueError('Saved submission does not match this solution/configuration')
    else:
        pending={'attempt':0,'created_at':now(),
                 'payload':make_payload(challenge,result,handle,repo,
                                        compute_ms=compute_milliseconds(directory,result))}
        atomic_json(path,pending)
    if pending.get('accepted_id'):
        return accept_proof(directory,challenge,pending['accepted_id'],handle,repo,api,
                            compute_ms=pending['payload'].get('compute_ms'))
    try:
        reply=api('/api/submissions',pending['payload'])
        if reply.get('ok') is not True: raise ValueError('Submission response did not confirm acceptance')
        accepted=reply['submission']
        payload=pending['payload']
        if any(accepted.get(k)!=v for k,v in [('curveId',payload['curve_id']),('round',payload['round']),('handle',handle),('signatureHex',payload['signature_hex']),('publicKeyHex',payload['public_key_hex'])]):
            raise ValueError('Submission response identity mismatch')
        if 'compute_ms' in payload and accepted.get('computeMs')!=payload['compute_ms']:
            raise ValueError('Submission response compute time mismatch')
        pending['accepted_id']=accepted['id']
        pending['response']=reply
    except ApiError as error:
        if error.status==409 and error.body.get('code')=='reused_nonce':
            compute_ms=pending['payload'].get('compute_ms')
            pending={'attempt':pending['attempt']+1,'created_at':now()}
            pending['payload']=make_payload(challenge,result,handle,repo,pending['attempt'],compute_ms=compute_ms)
            atomic_json(path,pending)
            raise RuntimeError('Nonce commitment already used; a fresh deterministic candidate was saved for retry') from error
        if error.status==409 and type(error.body.get('existingId')) is int:
            pending['accepted_id']=error.body['existingId']
        else: raise
    # Persist acceptance before the subsequent fetch, which may itself fail.
    atomic_json(path,pending)
    return accept_proof(directory,challenge,pending['accepted_id'],handle,repo,api,
                        compute_ms=pending['payload'].get('compute_ms'))

class Runner:
    def __init__(self,args):
        self.args=args;self.state=args.state.resolve();self.stop=threading.Event();self.child=None
        self.state.mkdir(parents=True,exist_ok=True)
        self.status={'started_at':now(),'pid':os.getpid(),'handle':args.handle,'repo':args.repo,'tasks':{}}

    def interrupted(self,*_):
        self.stop.set()
        if self.child is not None and self.child.poll() is None:
            self.child.send_signal(signal.SIGINT)

    def save_status(self,key=None,**values):
        if key is None: self.status.update(values)
        else: self.status['tasks'].setdefault(key,{}).update(values)
        self.status['updated_at']=now();atomic_json(self.state/'status.json',self.status)

    def discover(self):
        overview=request('/api/overview')
        selected=[c for c in overview['curves'] if c.get('track')=='prime' and c.get('bits',999)<=96]
        unsupported=[c['id'] for c in selected if c['id'] not in CURVES]
        if unsupported: raise ValueError(f'Unknown prime curves require a solver update: {unsupported}')
        round_number=overview['beacon']['round'];date=overview['beacon']['utcDate']
        datetime.strptime(date,'%Y-%m-%d')
        tasks={}
        for c in sorted(selected,key=lambda x:x['bits']):
            if c['id'] not in self.args.curves: continue
            directory=self.state/c['id']/str(round_number)
            path=directory/'challenge.json'
            challenge=read(path) if path.exists() and (directory/'receipt.json').exists() else request(f'/api/curve/{c["id"]}?date={date}')
            validate_challenge(challenge,c['id'],round_number)
            if path.exists():
                previous=validate_challenge(read(path),c['id'],round_number)
                if previous!=validate_challenge(challenge): raise ValueError('Stored target changed for the same curve and round')
            atomic_json(path,challenge)
            tasks[(c['id'],round_number)]=(directory,challenge)
        # Finish saved work from earlier days as well as today's new targets.
        for curve_id in self.args.curves:
            for path in (self.state/curve_id).glob('*/challenge.json'):
                challenge=read(path);curve,r,_=validate_challenge(challenge,curve_id)
                if str(r)!=path.parent.name: raise ValueError('Challenge directory round mismatch')
                if (curve.id,r) not in tasks and not (path.parent/'receipt.json').exists(): tasks[(curve.id,r)]=(path.parent,challenge)
        scheduled=[];long_search=False
        # Concentrate 96-bit work on the oldest unfinished target across days.
        # New targets are saved, but do not divide the available search time.
        order=lambda k:(CURVES[k[0]].bits,k[1]!=round_number if CURVES[k[0]].bits<=80 else False,k[1])
        for key in sorted(tasks,key=order):
            directory,challenge=tasks[key]
            if CURVES[key[0]].bits>80 and not (directory/'receipt.json').exists():
                if long_search:
                    self.save_status(f'{key[0]}/{key[1]}',phase='queued',reason='Waiting for the earlier 96-bit target')
                    continue
                long_search=True
            scheduled.append((directory,challenge))
        return scheduled

    def task(self,directory,challenge):
        curve,round_number,_=validate_challenge(challenge)
        key=f'{curve.id}/{round_number}'
        receipt_path=directory/'receipt.json'
        if receipt_path.exists():
            receipt=read(receipt_path);validate_proof(challenge,receipt['proof'],self.args.handle,self.args.repo)
            self.save_status(key,phase='submitted',proof_url=receipt['proof_url']);return True
        # A valid public proof can recover a lost local receipt without rerunning a search.
        for entry in challenge.get('dailyEntries',[]):
            if entry.get('handle')==self.args.handle:
                receipt=accept_proof(directory,challenge,entry['id'],self.args.handle,self.args.repo)
                self.save_status(key,phase='submitted',proof_url=receipt['proof_url']);return True
        result_path=directory/'solution.json'
        if not result_path.exists():
            binary=ROOT/'bin'/curve.id
            info=json.loads(subprocess.check_output([str(binary),'info'],text=True))
            if info['curveId']!=curve.id or int(info['order'],16)!=curve.n or int(info['fieldPrime'],16)!=curve.p: raise ValueError('Binary curve configuration mismatch')
            checkpoint=directory/'checkpoint.bin'
            args=[str(binary),'solve','--challenge',str(directory/'challenge.json'),
                  '--checkpoint',str(checkpoint),'--output',str(result_path),'--seconds',str(self.args.slice_seconds)]
            if checkpoint.exists(): args+=['--resume',str(checkpoint)]
            self.save_status(key,phase='solving',started_at=now());log(f'Searching {key}')
            begin_worker_timing(directory)
            start=time.monotonic()
            awake=None;observed=False
            try:
                with (directory/'solver.log').open('a') as stream:
                    self.child=subprocess.Popen(args,stdout=stream,stderr=stream)
                    awake=subprocess.Popen(['/usr/bin/caffeinate','-i','-w',str(self.child.pid)]) if sys.platform=='darwin' else None
                    code=self.child.wait();observed=True
                    self.child=None
            finally:
                elapsed=time.monotonic()-start
                finish_worker_timing(directory,elapsed,completed=observed)
                if awake is not None:
                    try: awake.wait(timeout=2)
                    except subprocess.TimeoutExpired: awake.terminate();awake.wait(timeout=5)
            if code: raise RuntimeError(f'{curve.id} solver exited {code}; see {directory}/solver.log')
            if self.stop.is_set(): self.save_status(key,phase='checkpointed');return False
            if not result_path.exists(): self.save_status(key,phase='checkpointed');return False
        result=read(result_path);validate_solution(challenge,result)
        compute_ms=compute_milliseconds(directory,result)
        self.save_status(key,phase='solved',compute_ms=compute_ms);log(f'Independently verified {key}; compute_ms={compute_ms}')
        if not self.args.submit:
            atomic_json(directory/'prepared-submission.json',make_payload(challenge,result,self.args.handle,self.args.repo,compute_ms=compute_ms))
            self.save_status(key,phase='solved_pending_submission');return True
        receipt=publish(directory,challenge,result,self.args.handle,self.args.repo)
        log(f'Accepted {key}: {receipt["proof_url"]}')
        self.save_status(key,phase='submitted',proof_url=receipt['proof_url']);return True

    def run(self):
        lock=(self.state/'runner.lock').open('a+')
        try: fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        except BlockingIOError: raise RuntimeError('Another runner already owns this state directory')
        lock.seek(0);lock.truncate();lock.write(str(os.getpid())+'\n');lock.flush()
        signal.signal(signal.SIGINT,self.interrupted);signal.signal(signal.SIGTERM,self.interrupted)
        failures=0
        try:
            while not self.stop.is_set():
                complete=True;failed=False
                try:
                    tasks=self.discover()
                    if not tasks: raise ValueError('No supported challenges in the catalog')
                    for directory,challenge in tasks:
                        if self.stop.is_set(): break
                        key=f'{challenge["curve"]["id"]}/{challenge["beacon"]["round"]}'
                        if challenge['curve']['bits']>80 and not complete:
                            self.save_status(key,phase='queued',reason='Smaller puzzles have priority')
                            continue
                        try: complete=self.task(directory,challenge) and complete
                        except Exception as error:
                            failed=True;complete=False;log(f'{key}: {error}');self.save_status(key,phase='retry_pending',error=str(error))
                except Exception as error:
                    failed=True;complete=False;log(f'Catalog/network error: {error}');self.save_status(last_error=str(error))
                if self.args.once: return 1 if failed else 0
                if complete and not self.args.watch: return 0
                failures=failures+1 if failed else 0
                delay=min(600,60*(2**min(failures-1,4))) if failed else (60 if complete else 1)
                self.save_status(phase='waiting',retry_seconds=delay)
                self.stop.wait(delay)
            return 0
        finally:
            if self.child is not None and self.child.poll() is None:
                self.child.send_signal(signal.SIGINT);self.child.wait(timeout=60)
            self.save_status(phase='stopped');lock.close()

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--state',type=Path,default=ROOT/'state')
    parser.add_argument('--handle',default=HANDLE)
    parser.add_argument('--repo',default=REPOSITORY)
    parser.add_argument('--curves',nargs='+',choices=list(CURVES),default=list(CURVES))
    parser.add_argument('--submit',action='store_true',help='Post verified signatures and the repository metadata to ecdlp.live')
    parser.add_argument('--watch',action='store_true',help='Keep polling for new daily challenges after all current tasks finish')
    parser.add_argument('--once',action='store_true',help='Run one pass (one bounded search slice per unfinished puzzle)')
    parser.add_argument('--slice-seconds',type=float,default=300)
    args=parser.parse_args()
    if not 0<args.slice_seconds<=3600: parser.error('slice-seconds must be in (0,3600]')
    canonical('ecdlp-36',1,args.handle)
    os.umask(0o077)
    try: return Runner(args).run()
    except Exception as error: log(str(error));return 1

if __name__=='__main__': sys.exit(main())
