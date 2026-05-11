#ifndef STRIDE
#define STRIDE 1024
#endif

__constant ulong KECCAK_RC[24] = {
    0x0000000000000001UL, 0x0000000000008082UL, 0x800000000000808aUL,
    0x8000000080008000UL, 0x000000000000808bUL, 0x0000000080000001UL,
    0x8000000080008081UL, 0x8000000000008009UL, 0x000000000000008aUL,
    0x0000000000000088UL, 0x0000000080008009UL, 0x000000008000000aUL,
    0x000000008000808bUL, 0x800000000000008bUL, 0x8000000000008089UL,
    0x8000000000008003UL, 0x8000000000008002UL, 0x8000000000000080UL,
    0x000000000000800aUL, 0x800000008000000aUL, 0x8000000080008081UL,
    0x8000000000008080UL, 0x0000000080000001UL, 0x8000000080008008UL
};

#define ROTL64(x, y) (((x) << (y)) | ((x) >> (64 - (y))))

inline ulong bswap64(ulong v) {
    return ((v & 0xff00000000000000UL) >> 56)
         | ((v & 0x00ff000000000000UL) >> 40)
         | ((v & 0x0000ff0000000000UL) >> 24)
         | ((v & 0x000000ff00000000UL) >> 8)
         | ((v & 0x00000000ff000000UL) << 8)
         | ((v & 0x0000000000ff0000UL) << 24)
         | ((v & 0x000000000000ff00UL) << 40)
         | ((v & 0x00000000000000ffUL) << 56);
}

// ─── Keccak f1600 permutation (fully unrolled theta, named B temps) ─

inline void keccak_f1600(ulong *s) {
    for (int r = 0; r < 24; r++) {
        // Theta — fully unrolled
        ulong C0 = s[0] ^ s[5] ^ s[10] ^ s[15] ^ s[20];
        ulong C1 = s[1] ^ s[6] ^ s[11] ^ s[16] ^ s[21];
        ulong C2 = s[2] ^ s[7] ^ s[12] ^ s[17] ^ s[22];
        ulong C3 = s[3] ^ s[8] ^ s[13] ^ s[18] ^ s[23];
        ulong C4 = s[4] ^ s[9] ^ s[14] ^ s[19] ^ s[24];

        ulong D0 = C4 ^ ROTL64(C1, 1);
        ulong D1 = C0 ^ ROTL64(C2, 1);
        ulong D2 = C1 ^ ROTL64(C3, 1);
        ulong D3 = C2 ^ ROTL64(C4, 1);
        ulong D4 = C3 ^ ROTL64(C0, 1);

        s[0]  ^= D0; s[5]  ^= D0; s[10] ^= D0; s[15] ^= D0; s[20] ^= D0;
        s[1]  ^= D1; s[6]  ^= D1; s[11] ^= D1; s[16] ^= D1; s[21] ^= D1;
        s[2]  ^= D2; s[7]  ^= D2; s[12] ^= D2; s[17] ^= D2; s[22] ^= D2;
        s[3]  ^= D3; s[8]  ^= D3; s[13] ^= D3; s[18] ^= D3; s[23] ^= D3;
        s[4]  ^= D4; s[9]  ^= D4; s[14] ^= D4; s[19] ^= D4; s[24] ^= D4;

        // Rho + Pi combined — named temporaries, no B[25] array
        ulong B00 = s[0];
        ulong B10 = ROTL64(s[1], 1);
        ulong B20 = ROTL64(s[2], 62);
        ulong B5  = ROTL64(s[3], 28);
        ulong B15 = ROTL64(s[4], 27);
        ulong B16 = ROTL64(s[5], 36);
        ulong B1  = ROTL64(s[6], 44);
        ulong B11 = ROTL64(s[7], 6);
        ulong B21 = ROTL64(s[8], 55);
        ulong B6  = ROTL64(s[9], 20);
        ulong B7  = ROTL64(s[10], 3);
        ulong B17 = ROTL64(s[11], 10);
        ulong B2  = ROTL64(s[12], 43);
        ulong B12 = ROTL64(s[13], 25);
        ulong B22 = ROTL64(s[14], 39);
        ulong B23 = ROTL64(s[15], 41);
        ulong B8  = ROTL64(s[16], 45);
        ulong B18 = ROTL64(s[17], 15);
        ulong B3  = ROTL64(s[18], 21);
        ulong B13 = ROTL64(s[19], 8);
        ulong B14 = ROTL64(s[20], 18);
        ulong B24 = ROTL64(s[21], 2);
        ulong B9  = ROTL64(s[22], 61);
        ulong B19 = ROTL64(s[23], 56);
        ulong B4  = ROTL64(s[24], 14);

        // Chi
        s[0]  = B00 ^ ((~B1)  & B2);
        s[1]  = B1  ^ ((~B2)  & B3);
        s[2]  = B2  ^ ((~B3)  & B4);
        s[3]  = B3  ^ ((~B4)  & B00);
        s[4]  = B4  ^ ((~B00) & B1);

        s[5]  = B5  ^ ((~B6)  & B7);
        s[6]  = B6  ^ ((~B7)  & B8);
        s[7]  = B7  ^ ((~B8)  & B9);
        s[8]  = B8  ^ ((~B9)  & B5);
        s[9]  = B9  ^ ((~B5)  & B6);

        s[10] = B10 ^ ((~B11) & B12);
        s[11] = B11 ^ ((~B12) & B13);
        s[12] = B12 ^ ((~B13) & B14);
        s[13] = B13 ^ ((~B14) & B10);
        s[14] = B14 ^ ((~B10) & B11);

        s[15] = B15 ^ ((~B16) & B17);
        s[16] = B16 ^ ((~B17) & B18);
        s[17] = B17 ^ ((~B18) & B19);
        s[18] = B18 ^ ((~B19) & B15);
        s[19] = B19 ^ ((~B15) & B16);

        s[20] = B20 ^ ((~B21) & B22);
        s[21] = B21 ^ ((~B22) & B23);
        s[22] = B22 ^ ((~B23) & B24);
        s[23] = B23 ^ ((~B24) & B20);
        s[24] = B24 ^ ((~B20) & B21);

        // Iota
        s[0] ^= KECCAK_RC[r];
    }
}

// ─── Mining kernel ──────────────────────────────────────────────

__kernel void hash_mine(
    __global uchar const *challenge,
    __global uchar const *difficulty,
    ulong base_nonce_hi,
    ulong base_nonce_mid_hi,
    ulong base_nonce_mid_lo,
    ulong base_nonce_lo,
    __global ulong *result_nonce_hi,
    __global ulong *result_nonce_mid_hi,
    __global ulong *result_nonce_mid_lo,
    __global ulong *result_nonce_lo,
    __global int *found
) {
    size_t gid = get_global_id(0);
    size_t gsize = get_global_size(0);

    // Cast byte buffers to ulong for direct access
    __global const ulong* ch   = (__global const ulong*)challenge;
    __global const ulong* diff = (__global const ulong*)difficulty;

    // Difficulty as BE u64 values (host writes u64::from_be_bytes)
    ulong d0 = diff[0];
    ulong d1 = diff[1];
    ulong d2 = diff[2];
    ulong d3 = diff[3];

    // Pre-compute constant nonce state words
    ulong n_hi_le     = bswap64(base_nonce_hi);
    ulong n_mid_hi_le = bswap64(base_nonce_mid_hi);

    // Varying nonce
    ulong cur_mid_lo = base_nonce_mid_lo;
    ulong cur_lo     = base_nonce_lo + gid;
    if (cur_lo < base_nonce_lo) cur_mid_lo++;

    for (ulong step = 0; step < STRIDE; step++) {
        // ── Absorb input into Keccak state (all ulong) ──────────
        ulong s[25] = {0};

        // Bytes 0-31: challenge (4 LE u64 words)
        s[0] = ch[0];
        s[1] = ch[1];
        s[2] = ch[2];
        s[3] = ch[3];

        // Bytes 32-63: nonce as uint256 BE → LE words = bswap64
        s[4] = n_hi_le;
        s[5] = n_mid_hi_le;
        s[6] = bswap64(cur_mid_lo);
        s[7] = bswap64(cur_lo);

        // Padding
        s[8]  = 0x0000000000000001UL;
        s[16] = 0x8000000000000000UL;

        // ── Keccak permutation ────────────────────────────────
        keccak_f1600(s);

        // ── Difficulty check with pre-filter ──────────────────
        ulong h0 = bswap64(s[0]);
        if (h0 > d0) goto next_nonce;
        if (h0 == d0) {
            ulong h1 = bswap64(s[1]);
            if (h1 > d1) goto next_nonce;
            if (h1 == d1) {
                ulong h2 = bswap64(s[2]);
                if (h2 > d2) goto next_nonce;
                if (h2 == d2) {
                    ulong h3 = bswap64(s[3]);
                    if (h3 >= d3) goto next_nonce;
                }
            }
        }

        // ── Found! Atomically record result ───────────────────
        if (atomic_cmpxchg(found, 0, 1) == 0) {
            *result_nonce_hi     = base_nonce_hi;
            *result_nonce_mid_hi = base_nonce_mid_hi;
            *result_nonce_mid_lo = cur_mid_lo;
            *result_nonce_lo     = cur_lo;
        }
        return;

    next_nonce:
        cur_lo += gsize;
        if (cur_lo < gsize) cur_mid_lo++;
    }
}
