//! Golden-hash regression tests: the exact tape byte streams and WAV bytes
//! for representative configurations, pinned after verification by
//! bit-level differential against the original makewav 5.0 (byte-identical
//! tape structure) and against the Go original. Any future regression in
//! stream construction or audio encoding trips these.
//!
//! Note: wav hashes depend on f64 sin() being reproduced bit-exactly by the
//! toolchain; if a compiler update ever breaks a wav hash but not the raw
//! hash, investigate before assuming a real regression.

use tapepath::*;

fn fnv(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn patterned(size: usize, mul: u8, shift: u32) -> Vec<u8> {
    (0..size)
        .map(|i| ((i & 0xff) as u8).wrapping_mul(mul) ^ (i >> shift) as u8)
        .collect()
}

fn raw(rom: &[u8], opts: &Options) -> Vec<u8> {
    let mut v = Vec::new();
    convert_raw(rom, opts, &mut v).unwrap();
    v
}

fn wav(rom: &[u8], opts: &Options) -> Vec<u8> {
    let mut v = Vec::new();
    convert(rom, opts, &mut v).unwrap();
    v
}

#[test]
fn golden_streams_and_waveforms() {
    let rom4k = patterned(4096, 37, 8);
    let rom2k = patterned(2048, 37, 8);
    let rom6k = patterned(6144, 37, 8);
    let rom8k = patterned(8192, 37, 8);

    let std_opts = Options::for_rom(&rom4k).unwrap();

    type Case = (&'static str, Vec<u8>, Options, u64, u64, usize);
    let cases: Vec<Case> = vec![
        (
            "std4k_sine",
            rom4k.clone(),
            std_opts.clone(),
            0xb797136122e5a5ef,
            0x17230d802d58b743,
            5286,
        ),
        (
            "std4k_square",
            rom4k.clone(),
            Options {
                waveform: Waveform::Square,
                ..std_opts.clone()
            },
            0xb797136122e5a5ef, // same byte stream as sine — waveform is audio-only
            0xa07525e6cc0fbdbf,
            5286,
        ),
        (
            "std4k_f0",
            rom4k.clone(),
            Options {
                speed: 0,
                ..std_opts.clone()
            },
            0xb686beade3837362, // wider bits -> fewer leader/trailer bytes per second
            0xc214e5c4f14cde14,
            4627,
        ),
        (
            "std4k_22k",
            rom4k.clone(),
            Options {
                format: Format::Mono22,
                ..std_opts.clone()
            },
            0x5bb7781d1745876d,
            0x4c2c16b9546aa441,
            5148,
        ),
        (
            "std4k_stereo",
            rom4k.clone(),
            Options {
                format: Format::Stereo44,
                ..std_opts.clone()
            },
            0xb797136122e5a5ef,
            0xabcec70e30b60013,
            5286,
        ),
        (
            "std2k",
            rom2k.clone(),
            Options::for_rom(&rom2k).unwrap(),
            0xfa087508840f89e3,
            0x890a0d353d2f3511,
            3222,
        ),
        (
            "std6k",
            rom6k.clone(),
            Options::for_rom(&rom6k).unwrap(),
            0x5e9339d0ab747ccb,
            0x896de28916be7aab,
            7350,
        ),
        (
            "cc_f8sc",
            rom8k.clone(),
            Options::for_rom_cc(&rom8k, BankMode::by_name("F8SC")).unwrap(),
            0x8becc589d623715d,
            0xb4ecc2788c8ec83b,
            9414,
        ),
    ];

    for (name, rom, opts, raw_hash, wav_hash, raw_len) in cases {
        let r = raw(&rom, &opts);
        assert_eq!(r.len(), raw_len, "{name}: raw stream length");
        assert_eq!(fnv(&r), raw_hash, "{name}: raw stream hash");
        let w = wav(&rom, &opts);
        assert_eq!(fnv(&w), wav_hash, "{name}: wav hash");
    }
}

#[test]
fn golden_chain() {
    let rom4k = patterned(4096, 37, 8);
    let rom4kb = patterned(4096, 53, 6);
    let opts = Options::for_rom(&rom4k).unwrap();
    let opts2 = Options {
        multiload: 1,
        ..opts.clone()
    };
    let loads = [Load::new(&rom4k[..], opts), Load::new(&rom4kb[..], opts2)];
    let mut r = Vec::new();
    convert_raw_multi(&loads, &mut r).unwrap();
    assert_eq!(r.len(), 11490);
    assert_eq!(fnv(&r), 0xdfc71aed38ef27c9, "chain raw hash");
    let mut w = Vec::new();
    convert_multi(&loads, &mut w).unwrap();
    assert_eq!(fnv(&w), 0x748603a3ae5019af, "chain wav hash");
}
