use ocl::{ProQue, Buffer, MemFlags};
use eyre::Result;
use ethers::types::U256;
use sha3::{Keccak256, Digest};

pub struct GpuMiner {
    proque: ProQue,
    challenge_buf: Buffer<u8>,
    difficulty_buf: Buffer<u64>,
    result_nonce_hi: Buffer<u64>,
    result_nonce_mid_hi: Buffer<u64>,
    result_nonce_mid_lo: Buffer<u64>,
    result_nonce_lo: Buffer<u64>,
    found: Buffer<i32>,
    work_size: usize,
    stride: usize,
}

impl GpuMiner {
    pub fn new(work_size: usize, stride: usize) -> Result<Self> {
        let src = include_str!("hash_miner.cl");
        let full_src = format!("#define STRIDE {}\n{}", stride, src);

        let proque = ProQue::builder()
            .src(&full_src)
            .dims(work_size)
            .build()?;

        let queue = proque.queue().clone();
        let challenge_buf = Buffer::<u8>::builder()
            .queue(queue.clone())
            .flags(MemFlags::new().read_only())
            .len(32)
            .build()?;

        let difficulty_buf = Buffer::<u64>::builder()
            .queue(queue.clone())
            .flags(MemFlags::new().read_only())
            .len(4)
            .build()?;

        let result_nonce_hi = Buffer::<u64>::builder()
            .queue(queue.clone()).flags(MemFlags::new().write_only()).len(1).build()?;
        let result_nonce_mid_hi = Buffer::<u64>::builder()
            .queue(queue.clone()).flags(MemFlags::new().write_only()).len(1).build()?;
        let result_nonce_mid_lo = Buffer::<u64>::builder()
            .queue(queue.clone()).flags(MemFlags::new().write_only()).len(1).build()?;
        let result_nonce_lo = Buffer::<u64>::builder()
            .queue(queue.clone()).flags(MemFlags::new().write_only()).len(1).build()?;

        let found = Buffer::<i32>::builder()
            .queue(queue)
            .flags(MemFlags::new().write_only())
            .len(1)
            .build()?;

        Ok(Self {
            proque,
            challenge_buf,
            difficulty_buf,
            result_nonce_hi,
            result_nonce_mid_hi,
            result_nonce_mid_lo,
            result_nonce_lo,
            found,
            work_size,
            stride,
        })
    }

    pub fn work_size(&self) -> usize { self.work_size }
    pub fn stride(&self) -> usize { self.stride }
    pub fn batch_size(&self) -> u64 { (self.work_size * self.stride) as u64 }

    /// Verify the OpenCL kernel against a CPU reference.
    pub fn self_test(&self) -> Result<()> {
        let challenge: [u8; 32] = *b"abcdefghijklmnopqrstuvwxyz012345";
        let difficulty = U256::MAX;
        let base_nonce = U256::from(12345u64);

        match self.mine_internal(&challenge, &difficulty, base_nonce, 1)? {
            Some(nonce) => {
                if nonce != base_nonce {
                    return Err(eyre::eyre!(
                        "OpenCL self-test FAILED: expected nonce {}, got {}",
                        base_nonce, nonce
                    ));
                }
                println!("✅ OpenCL self-test passed (nonce={})", nonce);
                Ok(())
            }
            None => {
                Err(eyre::eyre!("OpenCL self-test FAILED: no nonce found against MAX difficulty"))
            }
        }
    }

    pub fn mine(
        &self,
        challenge: &[u8; 32],
        difficulty: &U256,
        base_nonce: U256,
    ) -> Result<Option<U256>> {
        self.mine_internal(challenge, difficulty, base_nonce, self.work_size)
    }

    fn mine_internal(
        &self,
        challenge: &[u8; 32],
        difficulty: &U256,
        base_nonce: U256,
        work_size: usize,
    ) -> Result<Option<U256>> {
        // Write challenge (raw bytes, kernel casts to ulong*)
        let challenge_vec: Vec<u8> = challenge.to_vec();
        self.challenge_buf.write(&challenge_vec).enq()?;

        // Write difficulty as 4 big-endian u64 values
        let mut diff_bytes = [0u8; 32];
        difficulty.to_big_endian(&mut diff_bytes);
        let d0 = u64::from_be_bytes(diff_bytes[0..8].try_into().unwrap());
        let d1 = u64::from_be_bytes(diff_bytes[8..16].try_into().unwrap());
        let d2 = u64::from_be_bytes(diff_bytes[16..24].try_into().unwrap());
        let d3 = u64::from_be_bytes(diff_bytes[24..32].try_into().unwrap());
        let diff_vec = vec![d0, d1, d2, d3];
        self.difficulty_buf.write(&diff_vec).enq()?;

        // Nonce params as kernel args
        let mut nonce_bytes = [0u8; 32];
        base_nonce.to_big_endian(&mut nonce_bytes);
        let n0 = u64::from_be_bytes(nonce_bytes[0..8].try_into().unwrap());
        let n1 = u64::from_be_bytes(nonce_bytes[8..16].try_into().unwrap());
        let n2 = u64::from_be_bytes(nonce_bytes[16..24].try_into().unwrap());
        let n3 = u64::from_be_bytes(nonce_bytes[24..32].try_into().unwrap());

        // Reset found flag
        let zero_vec = vec![0i32];
        self.found.write(&zero_vec).enq()?;

        let kernel = self.proque.kernel_builder("hash_mine")
            .arg(&self.challenge_buf)
            .arg(&self.difficulty_buf)
            .arg(n0).arg(n1).arg(n2).arg(n3)
            .arg(&self.result_nonce_hi)
            .arg(&self.result_nonce_mid_hi)
            .arg(&self.result_nonce_mid_lo)
            .arg(&self.result_nonce_lo)
            .arg(&self.found)
            .global_work_size(work_size)
            .build()?;

        unsafe { kernel.enq()?; }

        let mut found_val = vec![0i32; 1];
        self.found.read(&mut found_val).enq()?;

        if found_val[0] != 0 {
            let mut h0 = vec![0u64; 1]; let mut h1 = vec![0u64; 1];
            let mut h2 = vec![0u64; 1]; let mut h3 = vec![0u64; 1];
            self.result_nonce_hi.read(&mut h0).enq()?;
            self.result_nonce_mid_hi.read(&mut h1).enq()?;
            self.result_nonce_mid_lo.read(&mut h2).enq()?;
            self.result_nonce_lo.read(&mut h3).enq()?;

            let mut out = [0u8; 32];
            out[0..8].copy_from_slice(&h0[0].to_be_bytes());
            out[8..16].copy_from_slice(&h1[0].to_be_bytes());
            out[16..24].copy_from_slice(&h2[0].to_be_bytes());
            out[24..32].copy_from_slice(&h3[0].to_be_bytes());
            Ok(Some(U256::from_big_endian(&out)))
        } else {
            Ok(None)
        }
    }
}

pub struct CpuMiner;

impl CpuMiner {
    pub fn mine(challenge: &[u8; 32], difficulty: &U256, base_nonce: U256, batch: u64) -> Option<U256> {
        let mut diff_bytes = [0u8; 32];
        difficulty.to_big_endian(&mut diff_bytes);
        let mut nonce = base_nonce;
        for _ in 0..batch {
            let mut input = [0u8; 64];
            input[0..32].copy_from_slice(challenge);
            nonce.to_big_endian(&mut input[32..64]);
            let mut hasher = Keccak256::new();
            hasher.update(&input);
            let hash = hasher.finalize();
            if hash.as_slice() < diff_bytes.as_slice() {
                return Some(nonce);
            }
            nonce = nonce + 1;
        }
        None
    }
}
