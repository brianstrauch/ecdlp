#include <metal_stdlib>
using namespace metal;
constant uint MASK = 0xfffff;
constant uint BATCH = WALK_BATCH;
struct U80 {
  uint v[4];
};
struct Walk {
  U80 x, y, a, b;
  uint infinity, found, age, steps;
};
struct Config {
  U80 order;
  uint rounds, dp_bits, walk_count, max_age;
};
struct CycleState {
  U80 minimum;
  uint count, valid, double_next, escapes;
};
bool ge(U80 a, U80 b) {
  for (int i = 3; i >= 0; i--) {
    if (a.v[i] != b.v[i])
      return a.v[i] > b.v[i];
  }
  return true;
}
U80 raw_sub(U80 a, U80 b) {
  U80 r;
  uint borrow = 0;
  for (uint i = 0; i < 4; i++) {
    uint sub = b.v[i] + borrow;
    r.v[i] = (a.v[i] - sub) & MASK;
    borrow = a.v[i] < sub;
  }
  return r;
}
U80 addm(U80 a, U80 b, U80 m) {
  U80 r;
  uint carry = 0;
  for (uint i = 0; i < 4; i++) {
    uint sum = a.v[i] + b.v[i] + carry;
    r.v[i] = sum & MASK;
    carry = sum >> 20;
  }
  if (carry || ge(r, m))
    r = raw_sub(r, m);
  return r;
}
U80 negm(U80 a, U80 m) {
  return (a.v[0] | a.v[1] | a.v[2] | a.v[3]) ? raw_sub(m, a) : a;
}
#define FIELD_TYPE F80
#define STORAGE_TYPE U80
#define STORAGE_BITS 20
/* FIELD32_IMPLEMENTATION */
uint branch(F80 x) {
  uint low=x.v[0], mid=x.v[1], high=x.v[2];
  return ((low ^ mid ^ high) * 0x9e3779b9u) >> 25;
}
struct LocalWalk {
  F80 x, y;
  U80 a, b;
  uint infinity, found, age, steps;
};
LocalWalk unpack_walk(Walk w) {
  return LocalWalk{unpack(w.x), unpack(w.y), w.a,   w.b,
                   w.infinity,  w.found,     w.age, w.steps};
}
Walk pack_walk(LocalWalk w) {
  return Walk{pack(w.x),  pack(w.y), w.a,   w.b,
              w.infinity, w.found,   w.age, w.steps};
}

// Same product-tree algorithm as the validated 96-bit solver, over F80.
F80 group_inverse(F80 value, threadgroup F80 *products,
                  threadgroup F80 *reciprocals, uint local_id) {
  products[GROUP_SIZE + local_id] = value;
  threadgroup_barrier(mem_flags::mem_threadgroup);
  for (uint width = GROUP_SIZE / 2; width; width >>= 1) {
    if (local_id < width) {
      uint node = width + local_id;
      products[node] = mul(products[2*node], products[2*node+1]);
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
  }
  if (local_id == 0) reciprocals[1] = inv(products[1]);
  threadgroup_barrier(mem_flags::mem_threadgroup);
  for (uint width = 1; width < GROUP_SIZE; width <<= 1) {
    if (local_id < width) {
      uint node = width + local_id;
      // Children still hold products. Save both before overwriting either;
      // nodes at this level have disjoint children and levels have barriers.
      F80 left = products[2*node], right = products[2*node+1];
      F80 parent = reciprocals[node];
      reciprocals[2*node] = mul(parent, right);
      reciprocals[2*node+1] = mul(parent, left);
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
  }
  return reciprocals[GROUP_SIZE + local_id];
}
kernel void walk_batch(device Walk *states [[buffer(0)]],
                       constant Walk *table [[buffer(1)]],
                       constant Config &cfg [[buffer(2)]],
                       device CycleState *cycles [[buffer(3)]],
                       uint tid [[thread_position_in_grid]],
                       uint local_id [[thread_index_in_threadgroup]]) {
  threadgroup F80 products[2*GROUP_SIZE];
  threadgroup F80 *reciprocals = products;
  LocalWalk w[BATCH];
  CycleState c[BATCH];
  F80 minimum[BATCH];
  for (uint k = 0; k < BATCH; k++) {
    if (tid * BATCH + k >= cfg.walk_count) {
      // Padding lanes must participate in every barrier with denominator 1.
      w[k] = LocalWalk{};
      w[k].infinity = 1;
      w[k].found = 1;
      c[k] = CycleState{};
      minimum[k] = field_zero();
      continue;
    }
    w[k] = unpack_walk(states[tid * BATCH + k]);
    w[k].found = 0;
    w[k].steps = 0;
    c[k] = cycles[tid * BATCH + k];
    c[k].escapes = 0;
    minimum[k] = unpack(c[k].minimum);
    if (!c[k].valid && !w[k].infinity) {
      minimum[k] = w[k].x;
      c[k].valid = 1;
      c[k].count = 0;
      c[k].double_next = 0;
    }
  }
  for (uint round = 0; round < cfg.rounds; round++) {
    F80 denominators[BATCH], prefix[BATCH];
    uint choices[BATCH], mode[BATCH];
    F80 product = field_one();
    for (uint k = 0; k < BATCH; k++) {
      choices[k] = branch(w[k].x);
      LocalWalk step = unpack_walk(table[choices[k]]);
      if (c[k].double_next)
        step = w[k];
      mode[k] = 0;
      denominators[k] = field_one();
      prefix[k] = product;
      if (!w[k].found) {
        if (w[k].infinity)
          mode[k] = 1;
        else if (equal(w[k].x, step.x)) {
          if (equal(w[k].y, step.y) && !equal(w[k].y, field_zero())) {
            mode[k] = 2;
            denominators[k] = add(w[k].y, w[k].y);
          } else
            mode[k] = 3;
        } else {
          mode[k] = 4;
          denominators[k] = sub(step.x, w[k].x);
        }
      }
      product = k == 0 ? denominators[k] : mul(product, denominators[k]);
    }
    F80 reciprocal = group_inverse(product, products, reciprocals, local_id);
    for (int k = int(BATCH) - 1; k >= 0; k--) {
      F80 inverse = k == 0 ? reciprocal : mul(reciprocal, prefix[k]);
      if (k != 0)
        reciprocal = mul(reciprocal, denominators[k]);
      if (mode[k] == 0)
        continue;
      LocalWalk step = unpack_walk(table[choices[k]]);
      bool escaped = c[k].double_next != 0;
      if (escaped)
        step = w[k];
      if (mode[k] == 1) {
        w[k].x = step.x;
        w[k].y = step.y;
        w[k].infinity = 0;
      } else if (mode[k] == 3) {
        w[k].x = field_zero();
        w[k].y = field_zero();
        w[k].infinity = 1;
      } else {
        F80 numerator = sub(step.y, w[k].y);
        if (mode[k] == 2) {
          F80 x_squared = square(w[k].x);
          numerator =
              sub(add(add(x_squared, x_squared), x_squared), F80{{3, 0, 0}});
        }
        F80 slope = mul(numerator, inverse);
        F80 x = sub(sub(square(slope), w[k].x), step.x);
        w[k].y = sub(mul(slope, sub(w[k].x, x)), w[k].y);
        w[k].x = x;
      }
      w[k].a = addm(w[k].a, step.a, cfg.order);
      w[k].b = addm(w[k].b, step.b, cfg.order);
      if (!w[k].infinity && (w[k].y.v[0] & 1u)) {
        w[k].y = raw_sub(FIELD_PRIME, w[k].y);
        w[k].a = negm(w[k].a, cfg.order);
        w[k].b = negm(w[k].b, cfg.order);
      }
      // Track the smallest x in a rolling 16-step window. A repetition
      // escapes on the next step by doubling this cycle minimum. Choosing
      // the minimum gives merging walks the same exit from a short cycle.
      if (escaped)
        c[k].escapes++;
      if (w[k].infinity) {
        c[k].valid = 0;
        c[k].double_next = 0;
      } else if (escaped || !c[k].valid) {
        minimum[k] = w[k].x;
        c[k].valid = 1;
        c[k].count = 0;
        c[k].double_next = 0;
      } else if (equal(w[k].x, minimum[k])) {
        c[k].double_next = 1;
      } else if (!ge(w[k].x, minimum[k])) {
        minimum[k] = w[k].x;
        c[k].count = 0;
      } else {
        c[k].count = (c[k].count + 1u) & 15u;
        if (c[k].count == 0)
          minimum[k] = w[k].x;
      }
      w[k].steps++;
      w[k].age++;
      uint low = pack(w[k].x).v[0]; // dp_bits <= 24; combine storage limbs.
      low |= pack(w[k].x).v[1] << 20;
      if (!w[k].infinity && (low & ((1u << cfg.dp_bits) - 1u)) == 0) {
        w[k].found = 1;
        w[k].age = 0;
      } else if (w[k].age >= cfg.max_age)
        w[k].found = 2;
    }
  }
  for (uint k = 0; k < BATCH; k++) {
    if (tid * BATCH + k >= cfg.walk_count) continue;
    states[tid * BATCH + k] = pack_walk(w[k]);
    c[k].minimum = pack(minimum[k]);
    cycles[tid * BATCH + k] = c[k];
  }
}
struct Arithmetic {
  U80 a, b, product, quotient, sum, difference, double_difference, scalar_sum;
};
kernel void arithmetic_test(device Arithmetic *items [[buffer(0)]],
                            uint id [[thread_position_in_grid]]) {
  F80 a = unpack(items[id].a), b = unpack(items[id].b);
  items[id].product = pack(mul(a, b));
  items[id].quotient = pack(mul(a, inv(b)));
  items[id].sum = pack(add(a, b));
  items[id].difference = pack(sub(a, b));
  items[id].double_difference = pack(sub(sub(a, b), b));
  items[id].scalar_sum = addm(items[id].a, items[id].b, pack(FIELD_PRIME));
}
