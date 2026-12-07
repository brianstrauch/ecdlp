import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock,patch

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'scripts'))
from client import CURVES,HANDLE,REPOSITORY,atomic_json
from run import Runner
from timing import (begin_worker_timing,finish_worker_timing,compute_milliseconds,
                    load_timing,MAX_COMPUTE_MS)
from test_client import fixture


class TimingTests(unittest.TestCase):
    def test_accumulates_invocations_and_rounds_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory=Path(tmp)
            self.assertIsNone(compute_milliseconds(directory,{}))
            for seconds in [1.2502,2.5002,0.0002]:
                begin_worker_timing(directory)
                self.assertIsNone(compute_milliseconds(directory,{}))
                finish_worker_timing(directory,seconds)
            self.assertEqual(load_timing(directory)['invocations'],3)
            self.assertEqual(compute_milliseconds(directory,{'searchSeconds':3}),3751)

    def test_unrecorded_worker_stays_incomplete_after_resume(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory=Path(tmp)
            begin_worker_timing(directory);finish_worker_timing(directory,3)
            begin_worker_timing(directory)
            # Simulate a killed runner: there is no matching finish record.
            begin_worker_timing(directory);finish_worker_timing(directory,4)
            self.assertEqual(load_timing(directory)['completed_process_seconds'],7)
            self.assertIsNone(compute_milliseconds(directory,{}))

    def test_unobserved_worker_is_incomplete(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory=Path(tmp)
            begin_worker_timing(directory);finish_worker_timing(directory,1,completed=False)
            self.assertFalse(load_timing(directory)['active'])
            self.assertIsNone(compute_milliseconds(directory,{}))

    def test_imported_legacy_or_explicitly_incomplete_work_is_not_reported(self):
        histories=[('checkpoint.bin',None),('solution.json',{}),
                   ('worker-timing.json',{'completed_process_seconds':10,'invocations':1}),
                   ('timing.json',{'complete':False})]
        for name,value in histories:
            with self.subTest(name=name),tempfile.TemporaryDirectory() as tmp:
                directory=Path(tmp)
                if value is None: (directory/name).write_bytes(b'checkpoint')
                else: atomic_json(directory/name,value)
                begin_worker_timing(directory);finish_worker_timing(directory,1)
                self.assertIsNone(compute_milliseconds(directory,{}))

    def test_search_time_exposes_partial_accounting(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory=Path(tmp)
            begin_worker_timing(directory);finish_worker_timing(directory,5)
            self.assertIsNone(compute_milliseconds(directory,{'searchSeconds':9}))
            self.assertEqual(compute_milliseconds(directory,{'searchSeconds':4}),5000)

    def test_invalid_durations_do_not_overwrite_active_record(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory=Path(tmp);begin_worker_timing(directory)
            for value in [-1,True,float('nan'),float('inf')]:
                with self.subTest(value=value),self.assertRaises(ValueError):
                    finish_worker_timing(directory,value)
            self.assertTrue(load_timing(directory)['active'])
            finish_worker_timing(directory,(MAX_COMPUTE_MS+1)/1000)
            with self.assertRaises(ValueError): compute_milliseconds(directory,{})

    def test_runner_resume_excludes_downtime_and_prepares_compute_ms(self):
        challenge,result=fixture();result['searchSeconds']=3.5
        curve=CURVES[challenge['curve']['id']];launches=[]
        info=json.dumps({'curveId':curve.id,'order':f'{curve.n:x}','fieldPrime':f'{curve.p:x}'})
        with tempfile.TemporaryDirectory() as tmp:
            state=Path(tmp);directory=state/curve.id/str(challenge['beacon']['round'])
            atomic_json(directory/'challenge.json',challenge)
            def popen(command,**kwargs):
                process=Mock(pid=123)
                if command[0]=='/usr/bin/caffeinate':
                    process.wait.return_value=0
                    return process
                launches.append(command)
                def wait():
                    if len(launches)==1: (directory/'checkpoint.bin').write_bytes(b'checkpoint')
                    else: atomic_json(directory/'solution.json',result)
                    return 0
                process.wait.side_effect=wait
                return process
            args=SimpleNamespace(state=state,handle=HANDLE,repo=REPOSITORY,slice_seconds=300,submit=False)
            with patch('run.subprocess.check_output',return_value=info),\
                 patch('run.subprocess.Popen',side_effect=popen),\
                 patch('run.time.monotonic',side_effect=[10,12.5,1000,1003.25]),\
                 patch('run.log'):
                self.assertFalse(Runner(args).task(directory,challenge))
                # A fresh runner resumes the checkpoint almost 1,000 seconds later.
                self.assertTrue(Runner(args).task(directory,challenge))
            self.assertNotIn('--resume',launches[0]);self.assertIn('--resume',launches[1])
            self.assertEqual(load_timing(directory)['invocations'],2)
            payload=json.loads((directory/'prepared-submission.json').read_text())
            self.assertEqual(payload['compute_ms'],5750)


if __name__=='__main__': unittest.main()
