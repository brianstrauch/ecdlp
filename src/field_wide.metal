// Three native 32-bit words; the 80-bit field has a 16-bit top word.
// Host/checkpoint encodings remain four 20-bit or four 24-bit limbs.
struct FIELD_TYPE { uint v[3]; };
#if FIELD_BITS == 96
constant uint TOP_BITS = 32, TOP_MASK = 0xffffffff, FIELD_C = 17;
constant uint DIV_BITS = 16, C_INVERSE = 0xf0f0f0f1u;
constant FIELD_TYPE FIELD_PRIME = {{0xffffffef, 0xffffffff, 0xffffffff}};
FIELD_TYPE unpack(STORAGE_TYPE a) {
  return FIELD_TYPE{{a.v[0] | (a.v[1]<<24),
    (a.v[1]>>8) | (a.v[2]<<16), (a.v[2]>>16) | (a.v[3]<<8)}};
}
STORAGE_TYPE pack(FIELD_TYPE a) {
  return STORAGE_TYPE{{a.v[0]&MASK, ((a.v[0]>>24)|(a.v[1]<<8))&MASK,
    ((a.v[1]>>16)|(a.v[2]<<16))&MASK, a.v[2]>>8}};
}
#else
constant uint TOP_BITS = 16, TOP_MASK = 0xffff, FIELD_C = 65;
constant uint DIV_BITS = 16, C_INVERSE = 0xc0fc0fc1u;
constant FIELD_TYPE FIELD_PRIME = {{0xffffffbf, 0xffffffff, 0xffff}};
FIELD_TYPE unpack(STORAGE_TYPE a) {
  return FIELD_TYPE{{a.v[0] | (a.v[1]<<20),
    (a.v[1]>>12) | (a.v[2]<<8) | (a.v[3]<<28), a.v[3]>>4}};
}
STORAGE_TYPE pack(FIELD_TYPE a) {
  return STORAGE_TYPE{{a.v[0]&MASK, ((a.v[0]>>20)|(a.v[1]<<12))&MASK,
    (a.v[1]>>8)&MASK, (a.v[1]>>28)|(a.v[2]<<4)}};
}
#endif
FIELD_TYPE field_zero() { return FIELD_TYPE{{0,0,0}}; }
FIELD_TYPE field_one() { return FIELD_TYPE{{1,0,0}}; }
bool equal(FIELD_TYPE a, FIELD_TYPE b) {
  return a.v[0]==b.v[0] && a.v[1]==b.v[1] && a.v[2]==b.v[2];
}
bool ge(FIELD_TYPE a, FIELD_TYPE b) {
  return a.v[2]!=b.v[2] ? a.v[2]>b.v[2] :
    (a.v[1]!=b.v[1] ? a.v[1]>b.v[1] : a.v[0]>=b.v[0]);
}
FIELD_TYPE raw_sub(FIELD_TYPE a, FIELD_TYPE b) {
  uint r0=a.v[0]-b.v[0], borrow=a.v[0]<b.v[0];
  uint t=a.v[1]-b.v[1], r1=t-borrow;
  borrow=uint(a.v[1]<b.v[1]) | uint(t<borrow);
  return FIELD_TYPE{{r0,r1,(a.v[2]-b.v[2]-borrow)&TOP_MASK}};
}
FIELD_TYPE add(FIELD_TYPE a, FIELD_TYPE b) {
  uint r0=a.v[0]+b.v[0], carry=r0<a.v[0];
  uint t=a.v[1]+b.v[1], r1=t+carry;
  carry=uint(t<a.v[1]) | uint(r1<t);
  t=a.v[2]+b.v[2]; uint r2=t+carry;
#if FIELD_BITS == 96
  carry=uint(t<a.v[2]) | uint(r2<t);
#else
  carry=r2>>16;
#endif
  FIELD_TYPE r={{r0,r1,r2&TOP_MASK}};
  if (carry || ge(r,FIELD_PRIME)) r=raw_sub(r,FIELD_PRIME);
  return r;
}
FIELD_TYPE sub(FIELD_TYPE a, FIELD_TYPE b) {
  FIELD_TYPE r=raw_sub(a,b);
  // raw_sub wraps modulo 2^FIELD_BITS; replace that wrap by p.
  if (!ge(a,b)) r=raw_sub(r,FIELD_TYPE{{FIELD_C,0,0}});
  return r;
}
FIELD_TYPE mul(FIELD_TYPE a, FIELD_TYPE b) {
  uint words[6]={0,0,0,0,0,0};
  // Each multiply-add is at most (2^32-1)^2+2*(2^32-1)=2^64-1.
  #pragma clang loop unroll(full)
  for (uint i=0;i<3;i++) {
    uint carry=0;
    #pragma clang loop unroll(full)
    for (uint j=0;j<3;j++) {
      ulong t=ulong(a.v[i])*b.v[j]+words[i+j]+carry;
      words[i+j]=uint(t); carry=uint(t>>32);
    }
    words[i+3]=carry;
  }
#if FIELD_BITS == 96
  uint hi0=words[3], hi1=words[4], hi2=words[5];
#else
  uint hi0=(words[2]>>16)|(words[3]<<16);
  uint hi1=(words[3]>>16)|(words[4]<<16), hi2=words[4]>>16;
#endif
  ulong t0=ulong(words[0])+ulong(FIELD_C)*hi0;
  ulong t1=ulong(words[1])+ulong(FIELD_C)*hi1+(t0>>32);
  ulong t2=ulong(words[2]&TOP_MASK)+ulong(FIELD_C)*hi2+(t1>>32);
  // Fold the high word twice more. After the first fold the remaining
  // overflow is <= FIELD_C; the next can only be one, with room below.
  #pragma clang loop unroll(full)
  for (uint pass=0;pass<2;pass++) {
    t0=ulong(uint(t0))+FIELD_C*(t2>>TOP_BITS);
    t1=ulong(uint(t1))+(t0>>32);
    t2=(t2&TOP_MASK)+(t1>>32);
  }
  FIELD_TYPE r={{uint(t0),uint(t1),uint(t2)}};
  if (ge(r,FIELD_PRIME)) r=raw_sub(r,FIELD_PRIME);
  return r;
}
FIELD_TYPE square(FIELD_TYPE a) {
  return mul(a,a);
}
FIELD_TYPE shift_integer(FIELD_TYPE a,uint bits) {
  return FIELD_TYPE{{(a.v[0]>>bits)|(a.v[1]<<(32-bits)),
    (a.v[1]>>bits)|(a.v[2]<<(32-bits)),a.v[2]>>bits}};
}
FIELD_TYPE divide_difference(FIELD_TYPE a,FIELD_TYPE b,uint bits) {
  // ((a-b)+t*p)/2^bits, with t chosen to cancel the low bits.
  uint t=((a.v[0]-b.v[0])*C_INVERSE)&((1u<<bits)-1);
  long d0=long(a.v[0])-b.v[0]-long(FIELD_C)*t;
  long d1=long(a.v[1])-b.v[1]+(d0>>32);
  long d2=long(a.v[2])-b.v[2]+(d1>>32);
  long high=(d2>>bits)+(long(t)<<(TOP_BITS-bits));
  FIELD_TYPE r={{(uint(d0)>>bits)|(uint(d1)<<(32-bits)),
    (uint(d1)>>bits)|(uint(d2)<<(32-bits)),uint(high)&TOP_MASK}};
  if (high<0) r=raw_sub(r,FIELD_TYPE{{FIELD_C,0,0}});
  return r;
}
FIELD_TYPE divide_power_two(FIELD_TYPE a,uint bits) {
  return divide_difference(a,field_zero(),bits);
}
FIELD_TYPE choose(FIELD_TYPE a,FIELD_TYPE b,bool take_b) {
  return FIELD_TYPE{{select(a.v[0],b.v[0],take_b),select(a.v[1],b.v[1],take_b),
    select(a.v[2],b.v[2],take_b)}};
}
FIELD_TYPE inverse_small(uint u,uint v,FIELD_TYPE x,FIELD_TYPE y) {
  while (u!=1u) {
    bool exchange=u<v;
    uint large=max(u,v); v=min(u,v);
    FIELD_TYPE nx=choose(x,y,exchange); y=choose(y,x,exchange);
    u=large-v; uint bits=ctz(u|(1u<<DIV_BITS)); u>>=bits;
    x=divide_difference(nx,y,bits);
    while ((u&1u)==0) {
      bits=ctz(u|(1u<<DIV_BITS));u>>=bits;x=divide_power_two(x,bits);
    }
  }
  return x;
}
FIELD_TYPE inv(FIELD_TYPE a) {
  if (equal(a,field_zero())) return field_zero();
  FIELD_TYPE u=a,v=FIELD_PRIME,x=field_one(),y=field_zero();
  while ((u.v[0]&1u)==0) {
    uint bits=ctz(u.v[0]|(1u<<DIV_BITS));u=shift_integer(u,bits);x=divide_power_two(x,bits);
  }
  while (!equal(u,field_one())) {
    if ((u.v[1]|u.v[2]|v.v[1]|v.v[2])==0) return inverse_small(u.v[0],v.v[0],x,y);
    bool exchange=!ge(u,v);
    FIELD_TYPE nu=choose(u,v,exchange),nx=choose(x,y,exchange);
    v=choose(v,u,exchange);y=choose(y,x,exchange);u=raw_sub(nu,v);
    uint bits=ctz(u.v[0]|(1u<<DIV_BITS));u=shift_integer(u,bits);x=divide_difference(nx,y,bits);
    while ((u.v[0]&1u)==0) {
      bits=ctz(u.v[0]|(1u<<DIV_BITS));u=shift_integer(u,bits);x=divide_power_two(x,bits);
    }
  }
  return x;
}
