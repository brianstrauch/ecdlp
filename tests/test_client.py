import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'scripts'))
from client import (CURVES,HANDLE,REPOSITORY,ApiError,atomic_json,canonical,make_payload,
                    nonces,sign,validate_challenge,validate_solution,verify)
from run import publish
from timing import begin_worker_timing,finish_worker_timing

ROUND=34599412

def fixture(bits=36,secret=1234567):
    c=CURVES[f'ecdlp-{bits}'];q=c.mul(secret,c.g)
    challenge={'beacon':{'round':ROUND,'utcDate':'2026-12-07'},
               'curve':{'id':c.id,'track':'prime','bits':bits,'publicKey':{
                   'curveId':c.id,'round':ROUND,'xHex':f'{q[0]:x}','yHex':f'{q[1]:x}',
                   'compressedHex':c.compressed(q)}}}
    result={'curveId':c.id,'round':ROUND,'scalarHex':f'{secret:x}',
            'publicKeyX':f'{q[0]:x}','publicKeyY':f'{q[1]:x}'}
    return challenge,result

def bundle(payload,proof_id=123):
    return {'drand':{'round':payload['round']},
            'curve':{'id':payload['curve_id'],'derivedPublicKey':{'compressedHex':payload['public_key_hex']}},
            'proof':{'id':proof_id,'curveId':payload['curve_id'],'handle':payload['handle'],
                     'canonicalMessage':canonical(payload['curve_id'],payload['round'],payload['handle']).decode(),
                     'signatureHex':payload['signature_hex'],'clientMeta':payload['client_meta'],
                     'computeMsSelfReported':payload.get('compute_ms')}}

class ClientTests(unittest.TestCase):
    def test_rfc6979_p256_known_nonce(self):
        # RFC 6979 A.2.5, SHA-256 and "sample".
        # https://www.rfc-editor.org/rfc/rfc6979.html#appendix-A.2.5
        n=int('FFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551',16)
        d=int('C9AFA9D845BA75166B5C215767B1D6934E50C3DB36E89B127B8A622B120F6721',16)
        expected=int('A6E3C57DD01ABE90086538398355DD4C3B17AA873382B0F24D6129493D8AAD60',16)
        self.assertEqual(next(nonces(d,hashlib.sha256(b'sample').digest(),n)),expected)

    def test_all_curves_sign_verify_and_bind_identity(self):
        for c in CURVES.values():
            with self.subTest(curve=c.id):
                self.assertTrue(c.valid(c.g));self.assertIsNone(c.mul(c.n,c.g))
                challenge,result=fixture(c.bits)
                payload=make_payload(challenge,result)
                self.assertLessEqual(len(payload['client_meta']),140)
                self.assertIn(REPOSITORY,payload['client_meta'])
                q=c.decode(payload['public_key_hex']);message=canonical(c.id,ROUND,HANDLE)
                self.assertTrue(verify(c,q,message,payload['signature_hex']))
                self.assertFalse(verify(c,q,canonical(c.id,ROUND,'someone_else'),payload['signature_hex']))
                self.assertFalse(verify(c,q,canonical(c.id,ROUND+1,HANDLE),payload['signature_hex']))
                self.assertEqual(payload['signature_hex'],sign(c,1234567,message))
                self.assertNotEqual(payload['signature_hex'],sign(c,1234567,message,1))

    def test_reject_wrong_secret_target_and_round(self):
        challenge,result=fixture()
        result['scalarHex']='1'
        with self.assertRaises(ValueError): validate_solution(challenge,result)
        challenge,result=fixture();challenge['curve']['publicKey']['round']+=1
        with self.assertRaises(ValueError): validate_challenge(challenge)
        challenge,result=fixture();challenge['beacon']['round']+=1
        with self.assertRaises(ValueError): validate_challenge(challenge)
        challenge,result=fixture();challenge['curve']['publicKey']['xHex']='0'
        with self.assertRaises(ValueError): validate_challenge(challenge)

    def test_reject_high_s_and_bad_lengths(self):
        c=CURVES['ecdlp-52'];q=c.mul(1234567,c.g);m=canonical(c.id,ROUND,HANDLE)
        raw=bytes.fromhex(sign(c,1234567,m));s=int.from_bytes(raw[c.width:],'big')
        high=(raw[:c.width]+(c.n-s).to_bytes(c.width,'big')).hex()
        self.assertFalse(verify(c,q,m,high));self.assertFalse(verify(c,q,m,raw[:-1].hex()))

    def test_lost_response_reconciles_same_signed_payload(self):
        challenge,result=fixture();calls=[];accepted={}
        def api(path,payload=None):
            calls.append((path,payload))
            if payload is not None:
                if not accepted:
                    accepted.update(payload)
                    raise TimeoutError('Server accepted but response was lost')
                self.assertEqual(payload,accepted)
                raise ApiError(409,{'existingId':123,'error':'duplicate handle'})
            return bundle(accepted)
        with tempfile.TemporaryDirectory() as tmp:
            directory=Path(tmp)
            begin_worker_timing(directory);finish_worker_timing(directory,1.2345)
            with self.assertRaises(TimeoutError): publish(directory,challenge,result,HANDLE,REPOSITORY,api)
            self.assertTrue((directory/'submission.json').exists())
            self.assertEqual(accepted['compute_ms'],1235)
            # Later local accounting cannot change an already signed/saved request.
            begin_worker_timing(directory);finish_worker_timing(directory,10)
            receipt=publish(directory,challenge,result,HANDLE,REPOSITORY,api)
            self.assertEqual(receipt['proof_url'],'https://ecdlp.live/proof/123')
            self.assertEqual(receipt['proof']['computeMsSelfReported'],1235)
            self.assertTrue((directory/'receipt.json').exists())
            # A saved acceptance fetches the proof without another POST.
            before=len([p for _,p in calls if p is not None])
            publish(directory,challenge,result,HANDLE,REPOSITORY,api)
            self.assertEqual(before,len([p for _,p in calls if p is not None]))

    def test_nonce_conflict_saves_fresh_signature_for_retry(self):
        challenge,result=fixture()
        def api(path,payload=None): raise ApiError(409,{'code':'reused_nonce','existingId':999})
        with tempfile.TemporaryDirectory() as tmp:
            directory=Path(tmp)
            begin_worker_timing(directory);finish_worker_timing(directory,2.5)
            first=make_payload(challenge,result)
            with self.assertRaises(RuntimeError): publish(directory,challenge,result,HANDLE,REPOSITORY,api)
            saved=json.loads((directory/'submission.json').read_text())
            self.assertEqual(saved['attempt'],1)
            self.assertNotEqual(first['signature_hex'],saved['payload']['signature_hex'])
            self.assertEqual(saved['payload']['compute_ms'],2500)

    def test_success_reports_time_and_verifies_public_bundle(self):
        challenge,result=fixture();accepted={}
        def api(path,payload=None):
            if payload is not None:
                accepted.update(payload)
                return {'ok':True,'submission':{
                    'id':123,'curveId':payload['curve_id'],'round':payload['round'],
                    'handle':payload['handle'],'signatureHex':payload['signature_hex'],
                    'publicKeyHex':payload['public_key_hex'],'computeMs':payload['compute_ms']}}
            return bundle(accepted)
        with tempfile.TemporaryDirectory() as tmp:
            directory=Path(tmp)
            begin_worker_timing(directory);finish_worker_timing(directory,2.75)
            receipt=publish(directory,challenge,result,HANDLE,REPOSITORY,api)
            self.assertEqual(accepted['compute_ms'],2750)
            self.assertEqual(receipt['proof']['computeMsSelfReported'],2750)

    def test_reject_public_bundle_with_wrong_compute_time(self):
        challenge,result=fixture();accepted={}
        def api(path,payload=None):
            if payload is not None:
                accepted.update(payload)
                raise ApiError(409,{'existingId':123})
            proof=bundle(accepted);proof['proof']['computeMsSelfReported']=None
            return proof
        with tempfile.TemporaryDirectory() as tmp:
            directory=Path(tmp)
            begin_worker_timing(directory);finish_worker_timing(directory,1)
            with self.assertRaisesRegex(ValueError,'compute time mismatch'):
                publish(directory,challenge,result,HANDLE,REPOSITORY,api)
            self.assertFalse((directory/'receipt.json').exists())

    def test_compute_time_api_limits(self):
        challenge,result=fixture()
        for value in [-1,True,1.5,float('nan'),31_536_000_001]:
            with self.subTest(value=value),self.assertRaises(ValueError):
                make_payload(challenge,result,compute_ms=value)
        for value in [0,31_536_000_000]:
            self.assertEqual(make_payload(challenge,result,compute_ms=value)['compute_ms'],value)

    def test_reject_unrelated_duplicate_proof(self):
        challenge,result=fixture();payload=make_payload(challenge,result)
        def api(path,body=None):
            if body is not None: raise ApiError(409,{'existingId':123})
            other=bundle(payload);other['proof']['clientMeta']='unrelated repository'
            return other
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(ValueError): publish(Path(tmp),challenge,result,HANDLE,REPOSITORY,api)
            self.assertFalse((Path(tmp)/'receipt.json').exists())

    def test_throttle_preserves_pending_submission(self):
        challenge,result=fixture()
        def api(path,payload=None): raise ApiError(429,{'error':'rate limit'},'60')
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(ApiError): publish(Path(tmp),challenge,result,HANDLE,REPOSITORY,api)
            self.assertTrue((Path(tmp)/'submission.json').exists())
            self.assertFalse((Path(tmp)/'receipt.json').exists())

    def test_atomic_json_replaces_complete_document(self):
        with tempfile.TemporaryDirectory() as tmp:
            path=Path(tmp)/'state.json'
            atomic_json(path,{'a':1});atomic_json(path,{'b':2})
            self.assertEqual(json.loads(path.read_text()),{'b':2})
            self.assertFalse(path.with_name('state.json.tmp').exists())

if __name__=='__main__': unittest.main()
