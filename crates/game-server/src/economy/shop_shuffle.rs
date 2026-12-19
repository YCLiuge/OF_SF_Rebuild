//! The retail-compatible 20611 shop uses Python Random(string).shuffle for its deterministic shelf.
use sha2::{Digest, Sha512};
struct Mt {
    words: [u32; 624],
    index: usize,
}
impl Mt {
    fn seeded(seed: &str) -> Self {
        let mut bytes = seed.as_bytes().to_vec();
        bytes.extend_from_slice(&Sha512::digest(seed.as_bytes()));
        let keys: Vec<u32> = bytes
            .rchunks(4)
            .map(|part| part.iter().fold(0_u32, |x, b| (x << 8) | u32::from(*b)))
            .collect();
        let mut w = [0_u32; 624];
        w[0] = 19650218;
        for i in 1..624 {
            w[i] = 1812433253_u32
                .wrapping_mul(w[i - 1] ^ (w[i - 1] >> 30))
                .wrapping_add(i as u32);
        }
        let (mut i, mut j) = (1, 0);
        for _ in 0..624.max(keys.len()) {
            w[i] = (w[i] ^ (w[i - 1] ^ (w[i - 1] >> 30)).wrapping_mul(1664525))
                .wrapping_add(keys[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i == 624 {
                w[0] = w[623];
                i = 1;
            }
            if j == keys.len() {
                j = 0;
            }
        }
        for _ in 0..623 {
            w[i] = (w[i] ^ (w[i - 1] ^ (w[i - 1] >> 30)).wrapping_mul(1566083941))
                .wrapping_sub(i as u32);
            i += 1;
            if i == 624 {
                w[0] = w[623];
                i = 1;
            }
        }
        w[0] = 1 << 31;
        Self {
            words: w,
            index: 624,
        }
    }
    fn word(&mut self) -> u32 {
        if self.index == 624 {
            for i in 0..624 {
                let next = (self.words[i] & 0x80000000) | (self.words[(i + 1) % 624] & 0x7fffffff);
                self.words[i] = self.words[(i + 397) % 624]
                    ^ (next >> 1)
                    ^ if next & 1 != 0 { 0x9908b0df } else { 0 };
            }
            self.index = 0;
        }
        let mut y = self.words[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c5680;
        y ^= (y << 15) & 0xefc60000;
        y ^ (y >> 18)
    }
    fn below(&mut self, n: u32) -> u32 {
        loop {
            let value = self.word() >> n.leading_zeros();
            if value < n {
                return value;
            }
        }
    }
}
pub(super) fn shuffle<T>(seed: &str, values: &mut [T]) {
    let mut mt = Mt::seeded(seed);
    for end in (1..values.len()).rev() {
        let idx = mt.below((end + 1) as u32);
        values.swap(end, idx as usize);
    }
}

/// CPython random.sample(population, 4), including its pool/set cutoff at 21.
pub(super) fn sample_four(seed:&str, mut values:Vec<u32>)->Vec<u32>{
    let mut mt=Mt::seeded(seed);
    let n=values.len();
    let mut result=Vec::with_capacity(4);
    if n<=21{
        for i in 0..4.min(n){
            let index=mt.below((n-i) as u32) as usize;
            result.push(values[index]);
            values[index]=values[n-i-1];
        }
    }else{
        while result.len()<4{
            let value=values[mt.below(n as u32) as usize];
            if !result.contains(&value){result.push(value);}
        }
    }
    result
}
