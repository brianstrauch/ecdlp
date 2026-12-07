// Two active native words for p = 2^FIELD_BITS - FIELD_C (36, 52, 64).
// The third zero word preserves the point-code interface; it is optimized out.
struct F80 { uint v[3]; };
constant uint TOP_BITS = FIELD_BITS-32;
#if FIELD_BITS == 64
constant uint TOP_MASK = 0xffffffff;
#else
constant uint TOP_MASK = (1u << (FIELD_BITS-32))-1;
#endif
constant F80 FIELD_PRIME = {{0u-FIELD_C,TOP_MASK,0}};
F80 field_zero() { return F80{{0,0,0}}; }
F80 field_one() { return F80{{1,0,0}}; }
F80 unpack(U80 a) {
  return F80{{a.v[0] | (a.v[1]<<20),
    (a.v[1]>>12) | (a.v[2]<<8) | (a.v[3]<<28),0}};
}
U80 pack(F80 a) {
  return U80{{a.v[0]&MASK,((a.v[0]>>20)|(a.v[1]<<12))&MASK,
    (a.v[1]>>8)&MASK,a.v[1]>>28}};
}
bool equal(F80 a,F80 b) { return a.v[0]==b.v[0] && a.v[1]==b.v[1]; }
bool ge(F80 a,F80 b) { return a.v[1]!=b.v[1] ? a.v[1]>b.v[1] : a.v[0]>=b.v[0]; }
F80 raw_sub(F80 a,F80 b) {
  return F80{{a.v[0]-b.v[0],(a.v[1]-b.v[1]-uint(a.v[0]<b.v[0]))&TOP_MASK,0}};
}
F80 add(F80 a,F80 b) {
  uint low=a.v[0]+b.v[0], carry=uint(low<a.v[0]);
  uint t=a.v[1]+b.v[1], high=t+carry;
#if FIELD_BITS == 64
  carry=uint(t<a.v[1]) | uint(high<t);
#else
  carry=high>>TOP_BITS;
#endif
  F80 r={{low,high&TOP_MASK,0}};
  if(carry || ge(r,FIELD_PRIME)) r=raw_sub(r,FIELD_PRIME);
  return r;
}
F80 sub(F80 a,F80 b) {
  F80 r=raw_sub(a,b);
  if(!ge(a,b)) r=raw_sub(r,F80{{FIELD_C,0,0}});
  return r;
}
F80 mul(F80 a,F80 b) {
  uint w[4]={0,0,0,0};
  #pragma clang loop unroll(full)
  for(uint i=0;i<2;i++) {
    uint carry=0;
    #pragma clang loop unroll(full)
    for(uint j=0;j<2;j++) {
      ulong t=ulong(a.v[i])*b.v[j]+w[i+j]+carry;
      w[i+j]=uint(t);carry=uint(t>>32);
    }
    w[i+2]=carry;
  }
#if FIELD_BITS == 64
  uint h0=w[2],h1=w[3];
#else
  uint h0=(w[1]>>TOP_BITS)|(w[2]<<(32-TOP_BITS));
  uint h1=(w[2]>>TOP_BITS)|(w[3]<<(32-TOP_BITS));
#endif
  ulong t0=ulong(w[0])+ulong(FIELD_C)*h0;
  ulong t1=ulong(w[1]&TOP_MASK)+ulong(FIELD_C)*h1+(t0>>32);
  #pragma clang loop unroll(full)
  for(uint pass=0;pass<2;pass++) {
    t0=ulong(uint(t0))+FIELD_C*(t1>>TOP_BITS);
    t1=(t1&TOP_MASK)+(t0>>32);
  }
  F80 r={{uint(t0),uint(t1),0}};
  if(ge(r,FIELD_PRIME)) r=raw_sub(r,FIELD_PRIME);
  return r;
}
F80 square(F80 a) { return mul(a,a); }
F80 shift_integer(F80 a,uint bits) {
  return F80{{(a.v[0]>>bits)|(a.v[1]<<(32-bits)),a.v[1]>>bits,0}};
}
F80 divide_difference(F80 a,F80 b,uint bits) {
  uint t=((a.v[0]-b.v[0])*C_INVERSE)&((1u<<bits)-1);
  long d0=long(a.v[0])-b.v[0]-long(FIELD_C)*t;
  long d1=long(a.v[1])-b.v[1]+(d0>>32);
  long high=(d1>>bits)+(long(t)<<(TOP_BITS-bits));
  F80 r={{(uint(d0)>>bits)|(uint(d1)<<(32-bits)),uint(high)&TOP_MASK,0}};
  if(high<0) r=raw_sub(r,F80{{FIELD_C,0,0}});
  return r;
}
F80 divide_power_two(F80 a,uint bits) { return divide_difference(a,field_zero(),bits); }
F80 choose(F80 a,F80 b,bool take_b) {
  return F80{{select(a.v[0],b.v[0],take_b),select(a.v[1],b.v[1],take_b),0}};
}
F80 inverse_small(uint u,uint v,F80 x,F80 y) {
  while(u!=1u) {
    bool exchange=u<v;
    uint large=max(u,v);v=min(u,v);
    F80 nx=choose(x,y,exchange);y=choose(y,x,exchange);
    u=large-v;uint bits=ctz(u|(1u<<DIV_BITS));u>>=bits;
    x=divide_difference(nx,y,bits);
    while((u&1u)==0) {
      bits=ctz(u|(1u<<DIV_BITS));u>>=bits;x=divide_power_two(x,bits);
    }
  }
  return x;
}
F80 inv(F80 a) {
  if(equal(a,field_zero())) return field_zero();
  F80 u=a,v=FIELD_PRIME,x=field_one(),y=field_zero();
  while((u.v[0]&1u)==0) {
    uint bits=ctz(u.v[0]|(1u<<DIV_BITS));u=shift_integer(u,bits);x=divide_power_two(x,bits);
  }
  while(!equal(u,field_one())) {
    if((u.v[1]|v.v[1])==0) return inverse_small(u.v[0],v.v[0],x,y);
    bool exchange=!ge(u,v);
    F80 nu=choose(u,v,exchange),nx=choose(x,y,exchange);
    v=choose(v,u,exchange);y=choose(y,x,exchange);u=raw_sub(nu,v);
    uint bits=ctz(u.v[0]|(1u<<DIV_BITS));u=shift_integer(u,bits);x=divide_difference(nx,y,bits);
    while((u.v[0]&1u)==0) {
      bits=ctz(u.v[0]|(1u<<DIV_BITS));u=shift_integer(u,bits);x=divide_power_two(x,bits);
    }
  }
  return x;
}
