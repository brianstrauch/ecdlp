"""Durable accounting for active solver process wall time, across clean resumes."""
import json
import math
import os
from pathlib import Path

from client import atomic_json

MAX_COMPUTE_MS=31_536_000_000

def load_timing(directory):
    directory=Path(directory);path=directory/'worker-timing.json'
    if path.exists():
        record=json.loads(path.read_text())
        if record.get('version')!=1:
            record.update(version=1,complete=False,reason='Legacy timing does not establish coverage of every solver invocation')
    else:
        imported=(directory/'checkpoint.bin').exists() or (directory/'solution.json').exists()
        record={'version':1,'completed_process_seconds':0.0,'invocations':0,
                'complete':not imported,'active':False}
        if imported: record['reason']='Imported work has no complete process-time history'
    seconds=record.get('completed_process_seconds')
    if type(seconds) not in (int,float) or not math.isfinite(seconds) or seconds<0:
        raise ValueError('Invalid accumulated solver time')
    if type(record.get('invocations')) is not int or record['invocations']<0:
        raise ValueError('Invalid timing invocation count')
    marker=directory/'timing.json'
    if marker.exists() and json.loads(marker.read_text()).get('complete') is False:
        record.update(complete=False,reason='Historical work was explicitly marked as incompletely timed')
    return record

def begin_worker_timing(directory):
    record=load_timing(directory)
    if record.get('active'):
        record.update(complete=False,reason='A prior worker ended without a durable elapsed-time record')
    record.update(active=True,owner_pid=os.getpid())
    atomic_json(Path(directory)/'worker-timing.json',record)

def finish_worker_timing(directory,seconds,completed=True):
    if type(seconds) not in (int,float) or not math.isfinite(seconds) or seconds<0:
        raise ValueError('Invalid worker duration')
    record=load_timing(directory)
    if not record.get('active'): raise ValueError('No active worker timing record')
    record['completed_process_seconds']+=seconds
    record['invocations']+=1
    record['active']=False
    record.pop('owner_pid',None)
    if not completed:
        record.update(complete=False,reason='Worker completion could not be observed')
    atomic_json(Path(directory)/'worker-timing.json',record)

def compute_milliseconds(directory,result):
    """Report a complete measured duration, never a partial historical sum."""
    record=load_timing(directory)
    if record.get('complete') is not True or record.get('active') or record['invocations']==0:
        return None
    seconds=record['completed_process_seconds']
    search=result.get('searchSeconds')
    if search is not None:
        if type(search) not in (int,float) or not math.isfinite(search) or search<0:
            raise ValueError('Invalid solution search time')
        if seconds+0.001<search: return None
    milliseconds=math.floor(seconds*1000+0.5)
    if not 0<=milliseconds<=MAX_COMPUTE_MS:
        raise ValueError('Compute time exceeds the submission API range')
    return milliseconds
