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
            0xd54b873b8379ad3f,
            0x0241bd761e87aa1d,
            4626,
        ),
        (
            "std4k_square",
            rom4k.clone(),
            Options {
                waveform: Waveform::Square,
                ..std_opts.clone()
            },
            0xd54b873b8379ad3f, // same byte stream as sine — waveform is audio-only
            0xe120d84caa434941,
            4626,
        ),
        (
            "std4k_f1",
            rom4k.clone(),
            Options {
                speed: 1,
                ..std_opts.clone()
            },
            0xd2a2cd6299f911f4, // narrower bits -> more leader/trailer bytes per second
            0x9422b7c48a6349eb,
            5285,
        ),
        (
            "std4k_22k",
            rom4k.clone(),
            Options {
                format: Format::Mono22,
                ..std_opts.clone()
            },
            0x059881a7612fa05c,
            0x5da682788e2c0258,
            4805,
        ),
        (
            "std4k_stereo",
            rom4k.clone(),
            Options {
                format: Format::Stereo44,
                ..std_opts.clone()
            },
            0xd54b873b8379ad3f,
            0x03f610dcd79e4f42,
            4626,
        ),
        (
            "std2k",
            rom2k.clone(),
            Options::for_rom(&rom2k).unwrap(),
            0x529f825e6488ccf3,
            0xbe629f70cf2d6520,
            2562,
        ),
        (
            "std6k",
            rom6k.clone(),
            Options::for_rom(&rom6k).unwrap(),
            0x009a262aad14b85b,
            0x1f5dd0e587beb4c4,
            6690,
        ),
        (
            "cc_f8sc",
            rom8k.clone(),
            Options::for_rom_cc(&rom8k, BankMode::by_name("F8SC")).unwrap(),
            0xaf864ebf6815de02,
            0x4fee3ec954acd8d4,
            9413,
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
    assert_eq!(r.len(), 9679);
    assert_eq!(fnv(&r), 0xbcb1284e64baa4f8, "chain raw hash");
    let mut w = Vec::new();
    convert_multi(&loads, &mut w).unwrap();
    assert_eq!(fnv(&w), 0x96082d6e23261637, "chain wav hash");
}
