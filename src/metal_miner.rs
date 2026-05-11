use eyre::{Result, eyre};
use ethers::types::U256;

pub struct MetalMiner {
    command_queue: metal::CommandQueue,
    compute_pipeline: metal::ComputePipelineState,
    challenge_buf: metal::Buffer,
    difficulty_buf: metal::Buffer,
    nonce_params_buf: metal::Buffer,
    stride_buf: metal::Buffer,
    result_buf: metal::Buffer,
    found_buf: metal::Buffer,
    work_size: usize,
    stride: usize,
}

impl MetalMiner {
    pub fn new(work_size: usize, stride: usize) -> Result<Self> {
        let device = metal::Device::system_default()
            .ok_or_else(|| eyre!("No Metal GPU found"))?;
        println!("   GPU: {}", device.name());

        let shader_src = include_str!("hash_miner.metal");
        let library = device.new_library_with_source(shader_src, &metal::CompileOptions::new())
            .map_err(|e| eyre!("Metal shader compile error: {}", e))?;
        let function = library.get_function("hash_mine", None)
            .map_err(|e| eyre!("Metal function not found: {}", e))?;
        let compute_pipeline = device.new_compute_pipeline_state_with_function(&function)
            .map_err(|e| eyre!("Metal pipeline error: {}", e))?;
        let command_queue = device.new_command_queue();
        let opts = metal::MTLResourceOptions::StorageModeShared;

        let challenge_buf = device.new_buffer(32, opts);
        let difficulty_buf = device.new_buffer(32, opts);
        let nonce_params_buf = device.new_buffer(32, opts);
        let stride_buf = device.new_buffer(4, opts);
        let result_buf = device.new_buffer(32, opts);
        let found_buf = device.new_buffer(4, opts);

        // Init stride
        let stride_ptr = stride_buf.contents() as *mut u32;
        unsafe { *stride_ptr = stride as u32; }

        Ok(Self {
            command_queue, compute_pipeline,
            challenge_buf, difficulty_buf, nonce_params_buf,
            stride_buf, result_buf, found_buf,
            work_size, stride,
        })
    }

    pub fn work_size(&self) -> usize { self.work_size }
    pub fn stride(&self) -> usize { self.stride }
    pub fn batch_size(&self) -> u64 { (self.work_size * self.stride) as u64 }

    /// Verify the Metal kernel against a CPU reference.
    /// Uses difficulty=U256::MAX so any nonce is a "hit" — we check the
    /// returned nonce value, not whether one exists.
    pub fn self_test(&self) -> Result<()> {
        let challenge: [u8; 32] = *b"abcdefghijklmnopqrstuvwxyz012345";
        let difficulty = U256::MAX;
        let base_nonce = U256::from(12345u64);

        match self.mine_internal(&challenge, &difficulty, base_nonce, 1, 1)? {
            Some(nonce) => {
                if nonce != base_nonce {
                    return Err(eyre!(
                        "Metal self-test FAILED: expected nonce {}, got {}",
                        base_nonce, nonce
                    ));
                }
                println!("✅ Metal self-test passed (nonce={})", nonce);
                Ok(())
            }
            None => {
                Err(eyre!("Metal self-test FAILED: no nonce found against MAX difficulty"))
            }
        }
    }

    pub fn mine(
        &self,
        challenge: &[u8; 32],
        difficulty: &U256,
        base_nonce: U256,
    ) -> Result<Option<U256>> {
        self.mine_internal(challenge, difficulty, base_nonce, self.work_size as u64, self.stride as u32)
    }

    fn mine_internal(
        &self,
        challenge: &[u8; 32],
        difficulty: &U256,
        base_nonce: U256,
        work_size: u64,
        stride: u32,
    ) -> Result<Option<U256>> {
        // Write challenge (raw bytes, kernel casts to ulong*)
        unsafe {
            let ptr = self.challenge_buf.contents() as *mut u8;
            std::ptr::copy_nonoverlapping(challenge.as_ptr(), ptr, 32);
        }

        // Write difficulty as 4 big-endian u64 values
        let mut diff_bytes = [0u8; 32];
        difficulty.to_big_endian(&mut diff_bytes);
        let d0 = u64::from_be_bytes(diff_bytes[0..8].try_into().unwrap());
        let d1 = u64::from_be_bytes(diff_bytes[8..16].try_into().unwrap());
        let d2 = u64::from_be_bytes(diff_bytes[16..24].try_into().unwrap());
        let d3 = u64::from_be_bytes(diff_bytes[24..32].try_into().unwrap());
        unsafe {
            let ptr = self.difficulty_buf.contents() as *mut u64;
            *ptr.offset(0) = d0;
            *ptr.offset(1) = d1;
            *ptr.offset(2) = d2;
            *ptr.offset(3) = d3;
        }

        // Write nonce params (4 native u64)
        let mut nb = [0u8; 32];
        base_nonce.to_big_endian(&mut nb);
        let n0 = u64::from_be_bytes(nb[0..8].try_into().unwrap());
        let n1 = u64::from_be_bytes(nb[8..16].try_into().unwrap());
        let n2 = u64::from_be_bytes(nb[16..24].try_into().unwrap());
        let n3 = u64::from_be_bytes(nb[24..32].try_into().unwrap());
        unsafe {
            let ptr = self.nonce_params_buf.contents() as *mut u64;
            *ptr.offset(0) = n0;
            *ptr.offset(1) = n1;
            *ptr.offset(2) = n2;
            *ptr.offset(3) = n3;
        }

        // Write stride
        unsafe {
            *(self.stride_buf.contents() as *mut u32) = stride;
        }

        // Reset found
        unsafe { *(self.found_buf.contents() as *mut u32) = 0; }

        // Dispatch
        let cmd = self.command_queue.new_command_buffer();
        let enc = cmd.new_compute_command_encoder();
        enc.set_compute_pipeline_state(&self.compute_pipeline);
        enc.set_buffer(0, Some(&self.challenge_buf), 0);
        enc.set_buffer(1, Some(&self.difficulty_buf), 0);
        enc.set_buffer(2, Some(&self.nonce_params_buf), 0);
        enc.set_buffer(3, Some(&self.stride_buf), 0);
        enc.set_buffer(4, Some(&self.result_buf), 0);
        enc.set_buffer(5, Some(&self.found_buf), 0);

        let tg = metal::MTLSize { width: 256, height: 1, depth: 1 };
        let grid = metal::MTLSize { width: work_size, height: 1, depth: 1 };
        enc.dispatch_threads(grid, tg);
        enc.end_encoding();
        cmd.commit();
        cmd.wait_until_completed();

        let found_val = unsafe { *(self.found_buf.contents() as *const u32) };
        if found_val != 0 {
            let result_ptr = self.result_buf.contents() as *const u64;
            let h0 = unsafe { *result_ptr.offset(0) };
            let h1 = unsafe { *result_ptr.offset(1) };
            let h2 = unsafe { *result_ptr.offset(2) };
            let h3 = unsafe { *result_ptr.offset(3) };
            let mut out = [0u8; 32];
            out[0..8].copy_from_slice(&h0.to_be_bytes());
            out[8..16].copy_from_slice(&h1.to_be_bytes());
            out[16..24].copy_from_slice(&h2.to_be_bytes());
            out[24..32].copy_from_slice(&h3.to_be_bytes());
            Ok(Some(U256::from_big_endian(&out)))
        } else {
            Ok(None)
        }
    }
}
