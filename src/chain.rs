use ethers::prelude::*;
use eyre::{Result, eyre};
use std::sync::Arc;
use std::time::Duration;
use url::Url;

abigen!(
    HashContract,
    r#"[
        function getChallenge(address miner) external view returns (bytes32)
        function mine(uint256 nonce) external
        function currentDifficulty() public view returns (uint256)
        function currentReward() external view returns (uint256)
        function genesisComplete() public view returns (bool)
        function totalMints() public view returns (uint256)
        function totalMiningMinted() public view returns (uint256)
        function miningState() external view returns (uint256 era,uint256 reward,uint256 difficulty,uint256 minted,uint256 remaining,uint256 epoch,uint256 epochBlocksLeft_)
    ]"#
);

pub struct ChainClient {
    contract: HashContract<SignerMiddleware<Provider<Http>, LocalWallet>>,
    provider: Provider<Http>,
    miner_address: Address,
}

pub struct MiningState {
    pub era: U256,
    pub reward: U256,
    pub difficulty: U256,
    pub minted: U256,
    pub remaining: U256,
    pub epoch: U256,
    pub epoch_blocks_left: U256,
}

pub struct SubmitResult {
    pub tx_hash: TxHash,
    pub block_number: Option<U64>,
    pub success: bool,
}

impl Clone for ChainClient {
    fn clone(&self) -> Self {
        Self {
            contract: self.contract.clone(),
            provider: self.provider.clone(),
            miner_address: self.miner_address,
        }
    }
}

impl ChainClient {
    pub async fn new(
        rpc_url: &str,
        private_key: &str,
        contract_address: Address,
        proxy_url: Option<&str>,
    ) -> Result<Self> {
        let url: Url = rpc_url.parse()?;

        let http = if let Some(proxy) = proxy_url {
            let proxy_reqwest = reqwest::Proxy::all(proxy)?;
            let http_client = reqwest::ClientBuilder::new()
                .proxy(proxy_reqwest)
                .build()?;
            Http::new_with_client(url, http_client)
        } else {
            Http::new(url)
        };

        let provider = Provider::new(http);
        let wallet: LocalWallet = private_key.parse()?;
        let miner_address = wallet.address();
        let client = SignerMiddleware::new(provider.clone(), wallet.with_chain_id(1u64));
        let contract = HashContract::new(contract_address, Arc::new(client));
        Ok(Self { contract, provider, miner_address })
    }

    pub async fn get_challenge(&self) -> Result<[u8; 32]> {
        let challenge = self.contract.get_challenge(self.miner_address).call().await?;
        Ok(challenge.into())
    }

    pub async fn get_difficulty(&self) -> Result<U256> {
        let diff = self.contract.current_difficulty().call().await?;
        Ok(diff)
    }

    #[allow(dead_code)]
    pub async fn get_block_number(&self) -> Result<U64> {
        let block_num = self.provider.get_block_number().await?;
        Ok(block_num)
    }

    pub async fn get_mining_state(&self) -> Result<MiningState> {
        let (era, reward, difficulty, minted, remaining, epoch, epoch_blocks_left) =
            self.contract.mining_state().call().await?;
        Ok(MiningState { era, reward, difficulty, minted, remaining, epoch, epoch_blocks_left })
    }

    pub async fn submit_mine(
        &self,
        nonce: U256,
        max_priority_fee_gwei: f64,
        mut max_fee_gwei: f64,
        gas_limit_override: Option<u64>,
    ) -> Result<SubmitResult> {
        let initial_max_fee = max_fee_gwei;
        let priority_fee_wei: U256 = ethers::utils::parse_units(max_priority_fee_gwei, "gwei")?.into();
        let mut max_fee_wei: U256 = ethers::utils::parse_units(max_fee_gwei, "gwei")?.into();

        let calldata = self.contract
            .mine(nonce)
            .calldata()
            .ok_or_else(|| eyre!("calldata encoding failed for mine({})", nonce))?;
        let to_addr = self.contract.address();

        // Retry send_transaction on network errors (exponential backoff: 1s, 2s, 4s).
        // If the error is gas-related, auto-increase max_fee_gwei up to 10x.
        // We do NOT retry on receipt timeout or contract revert — those mean the
        // nonce is stale and resubmitting is pointless.
        const MAX_RETRIES: u32 = 3;
        const MAX_FEE_MULTIPLIER: f64 = 10.0;
        let mut last_err: Option<eyre::Report> = None;
        let client = self.contract.client();

        for attempt in 0..MAX_RETRIES {
            let mut tx = Eip1559TransactionRequest::new()
                .to(to_addr)
                .max_fee_per_gas(max_fee_wei)
                .max_priority_fee_per_gas(priority_fee_wei)
                .data(calldata.clone());
            if let Some(gas) = gas_limit_override {
                tx = tx.gas(gas);
            }

            match client.send_transaction(tx, None).await {
                Ok(pending) => {
                    let tx_hash = *pending;
                    match pending.await? {
                        Some(r) => {
                            return Ok(SubmitResult {
                                tx_hash,
                                block_number: r.block_number,
                                success: r.status == Some(1u64.into()),
                            });
                        }
                        None => {
                            return Err(eyre!(
                                "Transaction {} submitted but receipt never arrived (tx may still be pending)",
                                tx_hash
                            ));
                        }
                    }
                }
                Err(e) => {
                    let err_str = e.to_string().to_lowercase();
                    let is_gas_low = err_str.contains("base fee")
                        || err_str.contains("fee cap")
                        || err_str.contains("underpriced");

                    if is_gas_low && max_fee_gwei < initial_max_fee * MAX_FEE_MULTIPLIER {
                        max_fee_gwei = (max_fee_gwei * 2.0).min(initial_max_fee * MAX_FEE_MULTIPLIER);
                        if let Ok(units) = ethers::utils::parse_units(max_fee_gwei, "gwei") {
                            max_fee_wei = units.into();
                        }
                        eprintln!(
                            "⛽  Gas too low — auto-raising MAX_FEE to {:.1} Gwei (was {:.1})",
                            max_fee_gwei, initial_max_fee
                        );
                        // Count this as a same-attempt retry (don't consume retry budget)
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }

                    last_err = Some(eyre!("{}", e));
                    if attempt < MAX_RETRIES - 1 {
                        let delay = Duration::from_secs(1u64 << attempt);
                        eprintln!(
                            "⚠️  Submit attempt {}/{} failed: {}. Retrying in {}s...",
                            attempt + 1,
                            MAX_RETRIES,
                            last_err.as_ref().unwrap(),
                            delay.as_secs(),
                        );
                        tokio::time::sleep(delay).await;
                    }
                }
            }
        }

        Err(eyre!(
            "Submit failed after {} attempts: {}",
            MAX_RETRIES,
            last_err.unwrap()
        ))
    }

    pub fn miner_address(&self) -> Address {
        self.miner_address
    }
}
