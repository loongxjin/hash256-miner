mod chain;
mod gpu_miner;
mod metal_miner;

use chain::ChainClient;
use gpu_miner::CpuMiner;
use ethers::types::U256;
use eyre::Result;
use std::env;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;

const EPOCH_BLOCKS: u64 = 100; // matches contract constant

// ─── Backend Enum ────────────────────────────────────────────

enum MinerBackend {
    Metal(metal_miner::MetalMiner),
    OpenCL(gpu_miner::GpuMiner),
    Cpu,
}

impl MinerBackend {
    fn name(&self) -> &'static str {
        match self {
            Self::Metal(_) => "Metal",
            Self::OpenCL(_) => "OpenCL",
            Self::Cpu => "CPU",
        }
    }

    fn batch_size(&self) -> u64 {
        match self {
            Self::Metal(m) => m.batch_size(),
            Self::OpenCL(g) => g.batch_size(),
            Self::Cpu => 500_000,
        }
    }
}

// ─── Monitoring ──────────────────────────────────────────────

struct Monitor {
    total_hashes: AtomicU64,
    total_batches: AtomicU64,
    start_time: Instant,
}

impl Monitor {
    fn new() -> Self {
        Self {
            total_hashes: AtomicU64::new(0),
            total_batches: AtomicU64::new(0),
            start_time: Instant::now(),
        }
    }

    fn record_batch(&self, hashes: u64) {
        self.total_hashes.fetch_add(hashes, Ordering::Relaxed);
        self.total_batches.fetch_add(1, Ordering::Relaxed);
    }

    fn total_hashes(&self) -> u64 {
        self.total_hashes.load(Ordering::Relaxed)
    }

    fn hashrate_hps(&self) -> f64 {
        let total = self.total_hashes.load(Ordering::Relaxed);
        let secs = self.start_time.elapsed().as_secs_f64();
        if secs > 0.0 { total as f64 / secs } else { 0.0 }
    }
}

fn fmt_num(n: u64) -> String {
    if n >= 1_000_000_000 { format!("{:.2}B", n as f64 / 1e9) }
    else if n >= 1_000_000 { format!("{:.2}M", n as f64 / 1e6) }
    else if n >= 1_000 { format!("{:.2}K", n as f64 / 1e3) }
    else { format!("{}", n) }
}

fn fmt_dur(secs: f64) -> String {
    if secs.is_infinite() || secs.is_nan() { return "∞".to_string(); }
    if secs < 1.0 { return format!("{:.0}ms", secs * 1000.0); }
    if secs < 60.0 { return format!("{:.1}s", secs); }
    if secs < 3600.0 { return format!("{:.1}min", secs / 60.0); }
    if secs < 86400.0 { return format!("{:.1}h", secs / 3600.0); }
    if secs < 31536000.0 { return format!("{:.1}d", secs / 86400.0); }
    if secs < 3153600000.0 { return format!("{:.1}y", secs / 31536000.0); }
    format!("> {}y", fmt_num(secs as u64 / 31536000))
}

fn difficulty_bits(difficulty: &U256) -> f64 {
    let mut bytes = [0u8; 32];
    difficulty.to_big_endian(&mut bytes);
    let mut zero_bits = 0u32;
    for &b in &bytes {
        if b == 0 { zero_bits += 8; }
        else { zero_bits += b.leading_zeros(); break; }
    }
    (256 - zero_bits) as f64
}

// ─── Mining Cache ────────────────────────────────────────────

/// Cached challenge + difficulty, refreshed by a background task.
/// Uses a `watch` channel so the main loop always reads the latest value
/// without any RPC call.
/// Also monitors block number to detect epoch changes and force-refresh
/// the challenge immediately (instead of waiting for the next poll tick).
struct MiningCache {
    challenge: watch::Receiver<[u8; 32]>,
    difficulty: watch::Receiver<U256>,
}

impl MiningCache {
    /// Spawn background tasks for:
    /// 1. Periodic challenge + difficulty refresh
    /// 2. Epoch watchdog: polls block number every 5s and force-refreshes
    ///    challenge when the epoch changes
    fn spawn(client: ChainClient, refresh_interval: Duration, shutdown: Arc<AtomicBool>) -> Self {
        let (ch_tx, ch_rx) = watch::channel([0u8; 32]);
        let (diff_tx, diff_rx) = watch::channel(U256::zero());

        tokio::spawn(async move {
            let epoch_poll = Duration::from_secs(5);
            let mut current_epoch: u64 = 0;

            // Initial fetch
            if let Ok(bn) = client.get_block_number().await {
                current_epoch = bn.as_u64() / EPOCH_BLOCKS;
            }
            Self::do_refresh(&client, &ch_tx, &diff_tx).await;
            let mut last_full_refresh = Instant::now();

            loop {
                tokio::time::sleep(epoch_poll).await;
                if shutdown.load(Ordering::Relaxed) {
                    break;
                }

                // Poll epoch every 5s — force refresh if it changed
                let epoch_changed = match client.get_block_number().await {
                    Ok(bn) => {
                        let epoch = bn.as_u64() / EPOCH_BLOCKS;
                        if epoch != current_epoch {
                            current_epoch = epoch;
                            true
                        } else {
                            false
                        }
                    }
                    Err(_) => false,
                };

                if epoch_changed || last_full_refresh.elapsed() >= refresh_interval {
                    if epoch_changed {
                        eprintln!("\n🔄 [watchdog] Epoch changed to {} — force-refreshing challenge",
                                 current_epoch);
                    }
                    Self::do_refresh(&client, &ch_tx, &diff_tx).await;
                    last_full_refresh = Instant::now();
                }
            }
        });

        Self { challenge: ch_rx, difficulty: diff_rx }
    }

    async fn do_refresh(
        client: &ChainClient,
        ch_tx: &watch::Sender<[u8; 32]>,
        diff_tx: &watch::Sender<U256>,
    ) {
        match client.get_challenge().await {
            Ok(c) => { let _ = ch_tx.send(c); }
            Err(e) => { eprintln!("⚠️  [cache] challenge refresh failed: {}", e); }
        }
        match client.get_difficulty().await {
            Ok(d) => { let _ = diff_tx.send(d); }
            Err(e) => { eprintln!("⚠️  [cache] difficulty refresh failed: {}", e); }
        }
    }

    /// Get the latest cached challenge.
    fn challenge(&self) -> [u8; 32] {
        *self.challenge.borrow()
    }

    /// Get the latest cached difficulty.
    fn difficulty(&self) -> U256 {
        *self.difficulty.borrow()
    }
}

// ─── Main ────────────────────────────────────────────────────

#[tokio::main]
async fn main() -> Result<()> {
    dotenv::dotenv().ok();

    let rpc_url = env::var("ETH_RPC_URL")
        .unwrap_or_else(|_| "https://eth.llamarpc.com".to_string());
    let private_key = env::var("PRIVATE_KEY")
        .expect("❌ Set PRIVATE_KEY env var");
    let contract_address: ethers::types::Address = env::var("CONTRACT_ADDRESS")
        .expect("❌ Set CONTRACT_ADDRESS env var")
        .parse()?;

    let work_size: usize = env::var("WORK_SIZE")
        .unwrap_or_else(|_| "65536".to_string())
        .parse().unwrap_or(65536);
    let stride: usize = env::var("STRIDE")
        .unwrap_or_else(|_| "1024".to_string())
        .parse().unwrap_or(1024);
    let auto_submit: bool = env::var("AUTO_SUBMIT")
        .unwrap_or_else(|_| "true".to_string())
        .parse().unwrap_or(true);
    let max_priority_fee_gwei: f64 = env::var("MAX_PRIORITY_FEE_GWEI")
        .unwrap_or_else(|_| "0.5".to_string())
        .parse().unwrap_or(0.5);
    let max_fee_gwei: f64 = env::var("MAX_FEE_GWEI")
        .unwrap_or_else(|_| "100".to_string())
        .parse().unwrap_or(100.0);
    let gas_limit_override: Option<u64> = env::var("GAS_LIMIT_OVERRIDE")
        .ok()
        .and_then(|s| s.parse().ok());
    let proxy_url: Option<String> = env::var("PROXY_URL").ok();

    // Cache refresh interval (seconds). Default 15s.
    // challenge changes every ~100 blocks (~20 min), difficulty changes even less often.
    // 15s is a good balance: responsive enough, minimal RPC overhead.
    let cache_refresh_secs: u64 = env::var("CACHE_REFRESH_SECS")
        .unwrap_or_else(|_| "15".to_string())
        .parse().unwrap_or(15);

    println!();
    println!("  ██╗  ██╗ █████╗ ███████╗██╗  ██╗");
    println!("  ██║  ██║██╔══██╗██╔════╝██║  ██║");
    println!("  ███████║███████║███████╗███████║");
    println!("  ██╔══██║██╔══██║╚════██║██╔══██║   Miner v0.3.0");
    println!("  ██║  ██║██║  ██║███████║██║  ██║   Apple Silicon + Metal");
    println!();
    println!("   ⚙️  AUTO_SUBMIT={} | PRIORITY_FEE={:.1} / MAX_FEE={:.1} Gwei | CACHE_REFRESH={}s",
             auto_submit, max_priority_fee_gwei, max_fee_gwei, cache_refresh_secs);
    if let Some(ref proxy) = proxy_url {
        println!("   🌐 Proxy: {}", proxy);
    } else {
        println!("   🌐 Proxy: direct (no proxy)");
    }
    println!("  ╚═╝  ╚═╝╚═╝  ╚═╝╚══════╝╚═╝  ╚═╝");
    println!();

    // ── Init backend ─────────────────────────────────
    println!("🖥️  Hardware: Apple Silicon (Metal GPU)");
    println!();

    let backend = {
        println!("⏳ Trying Metal (Apple Silicon native)...");
        match metal_miner::MetalMiner::new(work_size, stride) {
            Ok(m) => {
                println!("✅ Metal backend: {} threads × {} stride = {} hashes/batch",
                         m.work_size(), m.stride(), m.batch_size());
                match m.self_test() {
                    Ok(()) => {}
                    Err(e) => {
                        return Err(eyre::eyre!("Metal self-test FAILED: {}", e));
                    }
                }
                MinerBackend::Metal(m)
            }
            Err(e1) => {
                println!("⚠️  Metal failed: {}", e1);
                println!("⏳ Trying OpenCL...");
                match gpu_miner::GpuMiner::new(work_size, stride) {
                    Ok(g) => {
                        println!("✅ OpenCL backend: {} threads × {} stride = {} hashes/batch",
                                 g.work_size(), g.stride(), g.batch_size());
                        match g.self_test() {
                            Ok(()) => {}
                            Err(e) => {
                                return Err(eyre::eyre!("OpenCL self-test FAILED: {}", e));
                            }
                        }
                        MinerBackend::OpenCL(g)
                    }
                    Err(e2) => {
                        println!("⚠️  OpenCL failed: {}", e2);
                        println!("⏳ Falling back to CPU");
                        MinerBackend::Cpu
                    }
                }
            }
        }
    };

    let batch_hashes = backend.batch_size();
    println!();
    println!("🔧 Backend: {} | {} hashes/batch", backend.name(), fmt_num(batch_hashes));
    println!();

    // ── Connect to chain ────────────────────────────
    println!("🔗 Connecting to Ethereum mainnet...");
    let client = ChainClient::new(&rpc_url, &private_key, contract_address, proxy_url.as_deref()).await?;
    println!("   Miner: {:?}", client.miner_address());
    println!();

    // ── Initial state ───────────────────────────────
    let state = client.get_mining_state().await?;
    let diff_bits = difficulty_bits(&state.difficulty);

    println!("⛏️  Mining State:");
    println!("   Era: {} | Reward: {} HASH | Epoch: {}", state.era, state.reward, state.epoch);
    println!("   Difficulty: {} (~{:.1} bits)", state.difficulty, diff_bits);
    println!("   Minted: {} / {} | Remaining: {}",
             state.minted, 18_900_000u64, state.remaining);
    println!("   Epoch blocks left: {}", state.epoch_blocks_left);

    let expected_attempts = 2f64.powf(diff_bits);
    let est = expected_attempts / (batch_hashes as f64);
    println!("   Expected batches to find: ~{:.0} (~{} batches)", expected_attempts, fmt_num(est as u64));
    println!();

    // ── Ctrl-C handler ─────────────────────────────
    let shutdown = Arc::new(AtomicBool::new(false));
    {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            tokio::signal::ctrl_c().await.ok();
            println!("\n🛑 Ctrl-C received, stopping gracefully...");
            shutdown.store(true, Ordering::Relaxed);
        });
    }

    // ── Start background cache ──────────────────────
    println!("🔄 Starting mining cache (refresh every {}s)...", cache_refresh_secs);
    let cache = MiningCache::spawn(
        client.clone(),
        Duration::from_secs(cache_refresh_secs),
        shutdown.clone(),
    );

    // Wait for initial values
    tokio::time::sleep(Duration::from_millis(500)).await;
    let init_challenge = cache.challenge();
    let init_difficulty = cache.difficulty();
    println!("   Challenge: 0x{}...{}", hex::encode(&init_challenge[..4]), hex::encode(&init_challenge[28..]));
    println!("   Difficulty: {} (~{:.1} bits)", init_difficulty, difficulty_bits(&init_difficulty));
    println!();

    let monitor = Arc::new(Monitor::new());
    let session_start = Instant::now();
    let mut success_count: u64 = 0;

    // Use full 256-bit random nonce to avoid overlap with other miners
    let mut rng = rand::thread_rng();
    let mut nonce_bytes = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rng, &mut nonce_bytes);
    let mut base_nonce = U256::from_big_endian(&nonce_bytes);

    let mut last_state_refresh = Instant::now();
    let mut last_challenge = cache.challenge();
    let mut last_difficulty = cache.difficulty();

    // ── Main loop ───────────────────────────────────
    loop {
        if shutdown.load(Ordering::Relaxed) {
            println!("👋 Shutting down...");
            break;
        }

        // Read from cache (no RPC blocking!)
        let challenge = cache.challenge();
        let difficulty = cache.difficulty();

        // Detect changes
        if challenge != last_challenge || difficulty != last_difficulty {
            let diff_bits = difficulty_bits(&difficulty);
            println!("\n🔄 Cache updated: difficulty {:.1} bits | challenge changed: {}",
                     diff_bits, challenge != last_challenge);
            last_challenge = challenge;
            last_difficulty = difficulty;
        }

        let diff_bits = difficulty_bits(&difficulty);
        let start = Instant::now();

        // GPU mining is synchronous (Metal objects are not Send — must
        // run on the creating thread). CPU mining is wrapped in
        // spawn_blocking to avoid blocking the tokio worker pool.
        let found_nonce = match &backend {
            MinerBackend::Metal(m) => m.mine(&challenge, &difficulty, base_nonce)?,
            MinerBackend::OpenCL(g) => g.mine(&challenge, &difficulty, base_nonce)?,
            MinerBackend::Cpu => {
                let ch = challenge;
                let diff = difficulty;
                tokio::task::spawn_blocking(move || {
                    CpuMiner::mine(&ch, &diff, base_nonce, batch_hashes)
                }).await?
            }
        };

        let elapsed = start.elapsed();
        monitor.record_batch(batch_hashes);

        match found_nonce {
            Some(nonce) => {
                let rate = batch_hashes as f64 / elapsed.as_secs_f64();

                println!();
                println!("🎉 ═════════════════════════════════════════════════");
                println!("   NONCE FOUND: {}", nonce);
                println!("   Time: {:?} | Rate: {:.2} MH/s", elapsed, rate / 1e6);
                println!("   Total scanned: {} hashes", fmt_num(monitor.total_hashes()));
                println!("═══════════════════════════════════════════════════");

                // Re-fetch latest challenge/difficulty to verify with current chain state
                let fresh_challenge = match client.get_challenge().await {
                    Ok(c) => c,
                    Err(e) => {
                        println!("⚠️  Failed to fetch fresh challenge for verification: {}", e);
                        println!("   Using cached challenge (may cause revert if epoch changed)");
                        challenge
                    }
                };
                let fresh_difficulty = match client.get_difficulty().await {
                    Ok(d) => d,
                    Err(e) => {
                        println!("⚠️  Failed to fetch fresh difficulty: {}", e);
                        difficulty
                    }
                };

                if verify_locally(&fresh_challenge, &fresh_difficulty, &nonce) {
                    println!("✅ Local verification passed");

                    if auto_submit {
                        println!("📤 AUTO_SUBMIT=on — submitting mine()...");
                        match client.submit_mine(
                            nonce, max_priority_fee_gwei, max_fee_gwei, gas_limit_override,
                        ).await {
                            Ok(result) => {
                                let icon = if result.success { "✅" } else { "❌ REVERTED" };
                                success_count += if result.success { 1 } else { 0 };
                                println!("{} Tx: {:?}", icon, result.tx_hash);
                                println!("   https://etherscan.io/tx/{:?}", result.tx_hash);
                                if let Some(bn) = result.block_number {
                                    println!("   Block: {} | Status: {}",
                                             bn, if result.success { "SUCCESS" } else { "REVERTED" });
                                }
                            }
                            Err(e) => println!("❌ Submit failed: {}", e),
                        }
                    } else {
                        println!("⏸️  AUTO_SUBMIT=off — waiting for manual confirmation");
                        println!("   Nonce: {}", nonce);
                        println!("");
                        println!("   Press [ENTER] to submit, [q] to skip, [e] to exit:");

                        let mut input = String::new();
                        std::io::stdin().read_line(&mut input).ok();
                        match input.trim() {
                            "" | "y" | "yes" => {
                                println!("📤 Submitting mine()...");
                                match client.submit_mine(
                                    nonce, max_priority_fee_gwei, max_fee_gwei, gas_limit_override,
                                ).await {
                                    Ok(result) => {
                                        let icon = if result.success { "✅" } else { "❌ REVERTED" };
                                        success_count += if result.success { 1 } else { 0 };
                                        println!("{} Tx: {:?}", icon, result.tx_hash);
                                        println!("   https://etherscan.io/tx/{:?}", result.tx_hash);
                                        if let Some(bn) = result.block_number {
                                            println!("   Block: {} | Status: {}",
                                                     bn, if result.success { "SUCCESS" } else { "REVERTED" });
                                        }
                                    }
                                    Err(e) => println!("❌ Submit failed: {}", e),
                                }
                            }
                            "q" | "skip" => println!("⏭️  Skipped this nonce"),
                            "e" | "exit" => {
                                println!("👋 Exiting...");
                                break;
                            }
                            _ => println!("⏭️  Unknown input, skipped"),
                        }
                    }

                    println!();
                    println!("📊 Session: {} hashes | {:.2} MH/s avg | {} successful mints",
                             fmt_num(monitor.total_hashes()), monitor.hashrate_hps() / 1e6, success_count);
                    println!();
                } else {
                    println!("❌ Local verify FAILED (epoch may have changed during search) — skipping");
                }

                // New random 256-bit nonce for next search
                rand::RngCore::fill_bytes(&mut rng, &mut nonce_bytes);
                base_nonce = U256::from_big_endian(&nonce_bytes);
            }
            None => {
                let rate = batch_hashes as f64 / elapsed.as_secs_f64();
                let expected = if rate > 0.0 { 2f64.powf(diff_bits) / rate } else { f64::INFINITY };

                print!("\r⛏️  [{}] [{:.1} MH/s] scanned {} | batch {:?} | ~{} to find   ",
                       backend.name(),
                       rate / 1e6,
                       fmt_num(monitor.total_hashes()),
                       elapsed,
                       fmt_dur(expected));
                use std::io::Write;
                std::io::stdout().flush().ok();

                base_nonce = base_nonce + U256::from(batch_hashes);
            }
        }

        // Periodic full state refresh (every 60s)
        if last_state_refresh.elapsed().as_secs() >= 60 {
            if let Ok(state) = client.get_mining_state().await {
                let new_bits = difficulty_bits(&state.difficulty);
                println!("\n📊 State refresh: Era {} | Minted {} | Difficulty {:.1} bits | {:.2} MH/s avg",
                         state.era, state.minted, new_bits, monitor.hashrate_hps() / 1e6);
                last_state_refresh = Instant::now();
            }
        }
    }

    // ── Session stats ─────────────────────────────────
    let elapsed = session_start.elapsed().as_secs_f64().max(0.001);
    let rate = monitor.total_hashes() as f64 / elapsed;
    println!("\n📊 Final Statistics:");
    println!("   Total Attempts: {}", fmt_num(monitor.total_hashes()));
    println!("   Successful Mints: {}", success_count);
    println!("   Average Hash Rate: {:.2} MH/s", rate / 1e6);
    println!("   Mining Duration: {:.1}s", elapsed);
    Ok(())
}

fn verify_locally(challenge: &[u8; 32], difficulty: &U256, nonce: &U256) -> bool {
    use sha3::Digest;
    let mut diff_bytes = [0u8; 32];
    difficulty.to_big_endian(&mut diff_bytes);
    let mut input = [0u8; 64];
    input[0..32].copy_from_slice(challenge);
    nonce.to_big_endian(&mut input[32..64]);
    let mut hasher = sha3::Keccak256::new();
    hasher.update(&input);
    let hash = hasher.finalize();
    hash.as_slice() < diff_bytes.as_slice()
}
