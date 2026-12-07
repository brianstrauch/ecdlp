import copy
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'scripts'))
from client import CURVES,HANDLE,REPOSITORY,atomic_json
from run import Runner
from test_client import fixture,ROUND


class QueueTests(unittest.TestCase):
    def args(self,state):
        return SimpleNamespace(state=state,handle=HANDLE,repo=REPOSITORY,
                               curves=list(CURVES),once=True,watch=True,submit=True)

    def test_oldest_96_target_survives_rollover_without_splitting_work(self):
        with tempfile.TemporaryDirectory() as tmp:
            state=Path(tmp);runner=Runner(self.args(state))
            current={c.id:fixture(c.bits)[0] for c in CURVES.values()}
            old=copy.deepcopy(current['ecdlp-96'])
            old['beacon'].update(round=ROUND-28800,utcDate='2026-12-06')
            old['curve']['publicKey']['round']=ROUND-28800
            directory=state/'ecdlp-96'/str(ROUND-28800)
            atomic_json(directory/'challenge.json',old)
            checkpoint=directory/'checkpoint.bin';checkpoint.write_bytes(b'retained work')
            overview={'beacon':current['ecdlp-96']['beacon'],
                      'curves':[{'id':c.id,'bits':c.bits,'track':'prime'} for c in CURVES.values()]}
            # Other tracks and harder prime curves must remain unselected.
            overview['curves']+=[{'id':'ss-36','bits':36,'track':'pairing'},
                                 {'id':'eccp-109','bits':109,'track':'prime'}]
            def api(path):
                if path=='/api/overview': return overview
                return current[path.split('/api/curve/')[1].split('?')[0]]
            with patch('run.request',side_effect=api):
                tasks=runner.discover()
                self.assertEqual([c['curve']['bits'] for _,c in tasks],[36,52,64,80,96])
                self.assertEqual(tasks[-1][1]['beacon']['round'],ROUND-28800)
                self.assertTrue((state/'ecdlp-96'/str(ROUND)/'challenge.json').exists())
                self.assertEqual(runner.status['tasks'][f'ecdlp-96/{ROUND}']['phase'],'queued')
                self.assertEqual(checkpoint.read_bytes(),b'retained work')
                # Completing the older target releases the next queued target.
                atomic_json(directory/'receipt.json',{'proof_url':'accepted'})
                tasks=runner.discover()
                self.assertEqual(tasks[-1][1]['beacon']['round'],ROUND)

    def test_smaller_pending_search_defers_96_until_next_pass(self):
        for smaller_complete in [False,True]:
            with self.subTest(smaller_complete=smaller_complete),tempfile.TemporaryDirectory() as tmp:
                state=Path(tmp);runner=Runner(self.args(state))
                tasks=[(state/'ecdlp-80',fixture(80)[0]),(state/'ecdlp-96',fixture(96)[0])]
                visited=[]
                def task(directory,challenge):
                    visited.append(challenge['curve']['id'])
                    return smaller_complete
                with patch.object(runner,'discover',return_value=tasks),\
                     patch.object(runner,'task',side_effect=task),patch('run.signal.signal'):
                    self.assertEqual(runner.run(),0)
                self.assertEqual(visited,['ecdlp-80','ecdlp-96'] if smaller_complete else ['ecdlp-80'])
                if not smaller_complete:
                    self.assertEqual(runner.status['tasks'][f'ecdlp-96/{ROUND}']['phase'],'queued')


if __name__=='__main__': unittest.main()
