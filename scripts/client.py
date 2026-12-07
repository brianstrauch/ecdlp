"""Independent curve arithmetic, RFC 6979 ECDSA, and ecdlp.live protocol."""
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import urllib.error
import urllib.request

ROOT=Path(__file__).resolve().parents[1]
API='https://ecdlp.live'
REPOSITORY='https://github.com/brianstrauch/ecdlp'
HANDLE='brianstrauch'

@dataclass(frozen=True)
class Curve:
    id:str
    bits:int
    p:int
    n:int
    b:int
    g:tuple

    @property
    def width(self): return (self.bits+7)//8

    def valid(self,q):
        return q is not None and 0<=q[0]<self.p and 0<=q[1]<self.p and (q[1]*q[1]-q[0]**3+3*q[0]-self.b)%self.p==0

    def add(self,a,b):
        if a is None: return b
        if b is None: return a
        x,y=a;u,v=b
        if x==u and (y+v)%self.p==0: return None
        slope=((3*x*x-3)*pow(2*y,-1,self.p) if a==b else (v-y)*pow(u-x,-1,self.p))%self.p
        z=(slope*slope-x-u)%self.p
        return z,(slope*(x-z)-y)%self.p

    def mul(self,k,q):
        result=None
        while k:
            if k&1: result=self.add(result,q)
            q=self.add(q,q);k>>=1
        return result

    def compressed(self,q):
        if not self.valid(q): raise ValueError('Invalid public point')
        return bytes([2+(q[1]&1)]).hex()+q[0].to_bytes(self.width,'big').hex()

    def decode(self,text):
        raw=bytes.fromhex(text)
        if len(raw)!=self.width+1 or raw[0] not in (2,3): raise ValueError('Invalid compressed encoding')
        x=int.from_bytes(raw[1:],'big')
        y=pow((x*x*x-3*x+self.b)%self.p,(self.p+1)//4,self.p)
        if y&1!=raw[0]&1: y=self.p-y
        q=(x,y)
        if not self.valid(q) or self.mul(self.n,q) is not None: raise ValueError('Invalid point/subgroup')
        return q

def load_curves():
    data=json.loads((ROOT/'curves.json').read_text())
    return {key:Curve(key,row['bits'],int(row['p'],16),int(row['n'],16),int(row['b'],16),
                      (int(row['gx'],16),int(row['gy'],16))) for key,row in data.items()}

CURVES=load_curves()

def canonical(curve_id,round_number,handle):
    if curve_id not in CURVES or type(round_number) is not int or round_number<=0: raise ValueError('Invalid curve/round')
    if not re.fullmatch(r'[A-Za-z0-9_]{1,15}',handle): raise ValueError('Invalid submission handle')
    return f'ecdlp.live|v1|{curve_id}|{round_number}|{handle}'.encode('ascii')

def bits2int(value,qlen):
    return int.from_bytes(value,'big') >> max(0,len(value)*8-qlen)

def nonces(secret,digest,n):
    """RFC 6979 sections 3.2 and 2.3; subsequent yields follow rejection steps."""
    qlen=n.bit_length();width=(qlen+7)//8
    seed=secret.to_bytes(width,'big')+(bits2int(digest,qlen)%n).to_bytes(width,'big')
    k=bytes(32);v=bytes([1])*32
    def mac(key,data): return hmac.new(key,data,hashlib.sha256).digest()
    k=mac(k,v+b'\x00'+seed);v=mac(k,v)
    k=mac(k,v+b'\x01'+seed);v=mac(k,v)
    while True:
        t=b''
        while len(t)<width: v=mac(k,v);t+=v
        candidate=bits2int(t,qlen)
        if 0<candidate<n: yield candidate
        k=mac(k,v+b'\x00');v=mac(k,v)

def sign(curve,secret,message,attempt=0):
    if not 0<secret<curve.n or type(attempt) is not int or not 0<=attempt<=10: raise ValueError('Invalid signing input')
    digest=hashlib.sha256(message).digest();z=bits2int(digest,curve.n.bit_length())%curve.n
    for index,k in enumerate(nonces(secret,digest,curve.n)):
        if index<attempt: continue
        point=curve.mul(k,curve.g);r=point[0]%curve.n
        s=pow(k,-1,curve.n)*(z+r*secret)%curve.n
        if r and s:
            s=min(s,curve.n-s)
            return (r.to_bytes(curve.width,'big')+s.to_bytes(curve.width,'big')).hex()
    raise RuntimeError('No signing nonce')

def verify(curve,q,message,signature):
    try:
        data=bytes.fromhex(signature)
        if len(data)!=2*curve.width or not curve.valid(q) or curve.mul(curve.n,q) is not None: return False
        r=int.from_bytes(data[:curve.width],'big');s=int.from_bytes(data[curve.width:],'big')
        if not (0<r<curve.n and 0<s<=curve.n//2): return False
        z=bits2int(hashlib.sha256(message).digest(),curve.n.bit_length())%curve.n
        w=pow(s,-1,curve.n)
        point=curve.add(curve.mul(z*w%curve.n,curve.g),curve.mul(r*w%curve.n,q))
        return point is not None and point[0]%curve.n==r
    except (ValueError,TypeError,OverflowError): return False

def validate_challenge(data,expected_id=None,expected_round=None):
    curve=CURVES[data['curve']['id']]
    if expected_id is not None and curve.id!=expected_id: raise ValueError('Wrong challenge curve')
    if data['curve'].get('track')!='prime' or data['curve']['bits']!=curve.bits: raise ValueError('Unsupported curve metadata')
    beacon=data['beacon'];round_number=beacon['round'];date=beacon['utcDate']
    midnight=int(datetime.strptime(date,'%Y-%m-%d').replace(tzinfo=timezone.utc).timestamp())
    # quicknet round at the first beacon on/after 00:00 UTC.
    expected_anchor=(midnight-1692803367+2)//3+1
    if type(round_number) is not int or round_number!=expected_anchor or round_number<=0: raise ValueError('Not a daily quicknet anchor')
    if expected_round is not None and round_number!=expected_round: raise ValueError('Wrong challenge round')
    key=data['curve']['publicKey']
    if key['curveId']!=curve.id or key['round']!=round_number: raise ValueError('Public key identity mismatch')
    q=(int(key['xHex'],16),int(key['yHex'],16))
    if not curve.valid(q) or curve.mul(curve.n,q) is not None or curve.compressed(q)!=key['compressedHex'].lower(): raise ValueError('Invalid challenge point')
    return curve,round_number,q

def validate_solution(challenge,result):
    curve,round_number,q=validate_challenge(challenge)
    if result.get('curveId',curve.id)!=curve.id or result.get('round',round_number)!=round_number: raise ValueError('Result identity mismatch')
    d=int(result['scalarHex'],16)
    if not 0<d<curve.n or curve.mul(d,curve.g)!=q: raise ValueError('Recovered scalar does not solve this challenge')
    if int(result['publicKeyX'],16)!=q[0] or int(result['publicKeyY'],16)!=q[1]: raise ValueError('Result coordinates mismatch')
    return d

def make_payload(challenge,result,handle=HANDLE,repo=REPOSITORY,attempt=0,compute_ms=None):
    curve,round_number,q=validate_challenge(challenge)
    secret=validate_solution(challenge,result)
    message=canonical(curve.id,round_number,handle)
    signature=sign(curve,secret,message,attempt)
    if not verify(curve,q,message,signature): raise ValueError('Independent signature check failed')
    meta=f'{repo} | Apple Metal; negation rho; native fields; in-place inversion'
    if not repo.startswith('https://github.com/') or len(meta)>140: raise ValueError('Invalid repository metadata')
    payload=dict(curve_id=curve.id,round=round_number,handle=handle,signature_hex=signature,
                 public_key_hex=curve.compressed(q),client_meta=meta)
    if compute_ms is not None:
        if type(compute_ms) is not int or not 0<=compute_ms<=31_536_000_000:
            raise ValueError('compute_ms must be integer milliseconds in the API range')
        payload['compute_ms']=compute_ms
    return payload

def atomic_json(path,value):
    path=Path(path);path.parent.mkdir(parents=True,exist_ok=True)
    temp=path.with_name(path.name+'.tmp')
    with temp.open('w') as stream:
        json.dump(value,stream,indent=2,sort_keys=True);stream.write('\n');stream.flush();os.fsync(stream.fileno())
    os.chmod(temp,0o600);temp.replace(path)
    descriptor=os.open(str(path.parent),os.O_RDONLY)
    try: os.fsync(descriptor)
    finally: os.close(descriptor)

class ApiError(RuntimeError):
    def __init__(self,status,body,retry_after=None):
        super().__init__(f'HTTP {status}: {body}');self.status=status;self.body=body;self.retry_after=retry_after

def request(path,payload=None):
    if not path.startswith('/api/') or '\n' in path: raise ValueError('Invalid API path')
    data=None if payload is None else json.dumps(payload).encode()
    headers={'User-Agent':'brianstrauch/ecdlp (+https://github.com/brianstrauch/ecdlp)','Accept':'application/json'}
    if data is not None: headers['Content-Type']='application/json'
    req=urllib.request.Request(API+path,data=data,headers=headers)
    try:
        with urllib.request.urlopen(req,timeout=30) as response: return json.load(response)
    except urllib.error.HTTPError as error:
        raw=error.read(16384)
        try: body=json.loads(raw)
        except (ValueError,UnicodeDecodeError): body={'error':raw.decode(errors='replace')}
        raise ApiError(error.code,body,error.headers.get('Retry-After')) from error

def validate_proof(challenge,entry,handle=HANDLE,repo=REPOSITORY):
    curve,round_number,q=validate_challenge(challenge)
    if entry.get('handle')!=handle or entry.get('round')!=round_number or entry.get('curveId')!=curve.id: raise ValueError('Proof identity mismatch')
    if entry.get('publicKeyHex','').lower()!=curve.compressed(q): raise ValueError('Proof public key mismatch')
    if not verify(curve,q,canonical(curve.id,round_number,handle),entry.get('signatureHex','')): raise ValueError('Invalid accepted proof signature')
    if repo not in (entry.get('clientMeta') or ''): raise ValueError('Existing proof does not contain the requested repository link')
    return entry['id']
