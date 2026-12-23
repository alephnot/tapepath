//! Round-trip verification: convert a ROM, parse the resulting WAV, decode
//! the tone-encoded bitstream, and check it against the Supercharger tape
//! format described in sctech.txt.
//!
//! The decoder mirrors what the tape path actually sees on hardware and in
//! Gopher2600's soundload: samples are binarized against the *mean* of the
//! signal (the soundload threshold), and a bit is the distance between two
//! upward crossings. Every cycle width in the file must be one of the exact
//! intended widths — zero bit, one bit or clearing tone — so a corrupted or
//! mistimed encoder has nowhere to hide.

use tapepath::{
    convert, convert_multi, convert_raw, convert_raw_multi, signal_info, validate, BankMode,
    ConvertError, Format, Load, Options, ValidateError, Waveform,
};

fn parse_wav(wav: &[u8]) -> (u16, u32, u16, Vec<u8>) {
    assert_eq!(&wav[0..4], b"RIFF");
    let riff_size = u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize;
    assert_eq!(riff_size + 8, wav.len(), "RIFF size must cover whole file");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(&wav[12..16], b"fmt ");
    let format = u16::from_le_bytes(wav[20..22].try_into().unwrap());
    assert_eq!(format, 1, "PCM");
    let channels = u16::from_le_bytes(wav[22..24].try_into().unwrap());
    let hz = u32::from_le_bytes(wav[24..28].try_into().unwrap());
    let byte_rate = u32::from_le_bytes(wav[28..32].try_into().unwrap());
    let block_align = u16::from_le_bytes(wav[32..34].try_into().unwrap());
    let depth = u16::from_le_bytes(wav[34..36].try_into().unwrap());
    assert_eq!(byte_rate, hz * u32::from(block_align));
    assert_eq!(block_align, channels * (depth / 8));
    assert_eq!(&wav[36..40], b"data");
    let data_len = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
    assert_eq!(data_len + 44, wav.len());
    let data = &wav[44..];

    // reduce to the 8-bit mono sample stream the encoder produced
    let samples = match (channels, depth) {
        (1, 8) => data.to_vec(),
        (2, 16) => {
            // -k2 expansion: frames are [0, s+0x80, 0, s+0x80]
            assert_eq!(data.len() % 4, 0);
            let mut out = Vec::with_capacity(data.len() / 4);
            for f in data.as_chunks::<4>().0 {
                assert_eq!(f[0], 0, "16-bit low byte");
                assert_eq!(f[2], 0, "right channel low byte");
                assert_eq!(f[1], f[3], "stereo channels identical");
                out.push(f[1].wrapping_sub(0x80));
            }
            out
        }
        other => panic!("unexpected wav format {:?}", other),
    };
    (channels, hz, depth, samples)
}

struct Sig {
    zero: usize,
    one: usize,
    tone: usize,
}

/// Decodes PCM samples to tape bytes, asserting every cycle is exactly
/// `sig.zero`, `sig.one` or `sig.tone` samples wide. Returns
/// (clearing_tone_cycles, bytes).
fn decode_samples(samples: &[u8], sig: Sig) -> (usize, Vec<u8>) {
    // binarize against the mean, as Gopher2600's soundload does
    let mean = samples.iter().map(|&s| s as u64).sum::<u64>() / samples.len() as u64;
    let high = |i: usize| (samples[i] as u64) > mean;

    // upward crossings = cycle starts
    let mut crossings: Vec<usize> = Vec::new();
    for i in 0..samples.len() {
        if high(i) && (i == 0 || !high(i - 1)) {
            crossings.push(i);
        }
    }
    assert!(crossings.len() > 2, "no signal");

    let mut widths: Vec<usize> = crossings.windows(2).map(|w| w[1] - w[0]).collect();
    widths.push(samples.len() - crossings.last().unwrap());

    let mut tones = 0usize;
    let mut bits: Vec<u8> = Vec::with_capacity(widths.len() / 8);
    for (n, w) in widths.iter().enumerate() {
        if *w == sig.tone {
            assert!(bits.is_empty(), "clearing tone after data began");
            tones += 1;
        } else if *w == sig.zero {
            bits.push(0);
        } else if *w == sig.one {
            bits.push(1);
        } else {
            panic!(
                "cycle {} has width {}, expected {}/{}/{}",
                n, w, sig.zero, sig.one, sig.tone
            );
        }
    }

    let (chunks, rest) = bits.as_chunks::<8>();
    assert!(rest.is_empty(), "bitstream not byte-aligned");
    let bytes = chunks
        .iter()
        .map(|c| c.iter().fold(0u8, |b, &bit| b << 1 | bit))
        .collect();
    (tones, bytes)
}

struct DecodedLoad {
    leader: usize,
    header: [u8; 8],
    /// (bank_byte, checksum, data) packets in tape order
    blocks: Vec<(u8, u8, Vec<u8>)>,
}

struct Tape {
    tones: usize,
    loads: Vec<DecodedLoad>,
    trailer: usize,
}

/// Parses a decoded byte stream into loads: 0x55 leader, 0x54 sync, 8-byte
/// header, per-block packets; chained loads separated by more leader; 0x00
/// trailer at the end.
fn parse_stream(bytes: &[u8]) -> Tape {
    let mut loads = Vec::new();
    let mut pos = 0usize;
    loop {
        let mut leader = 0usize;
        while pos < bytes.len() && bytes[pos] == 0x55 {
            pos += 1;
            leader += 1;
        }
        if pos >= bytes.len() || bytes[pos] != 0x54 {
            pos -= leader;
            break;
        }
        assert!(leader >= 256, "leader too short: {}", leader);

        let header: [u8; 8] = bytes[pos + 1..pos + 9].try_into().unwrap();
        assert_eq!(
            header[0..4]
                .iter()
                .chain(&header[5..8])
                .fold(header[4], |s, &b| s.wrapping_add(b)),
            0x55,
            "header checksum must bring total to $55"
        );

        let mut p = pos + 9;
        let mut blocks = Vec::with_capacity(header[3] as usize);
        for _ in 0..header[3] {
            let (bank, checksum) = (bytes[p], bytes[p + 1]);
            let data = bytes[p + 2..p + 258].to_vec();
            let total = data
                .iter()
                .fold(bank.wrapping_add(checksum), |s, &b| s.wrapping_add(b));
            assert_eq!(total, 0x55, "block checksum");
            blocks.push((bank, checksum, data));
            p += 258;
        }
        loads.push(DecodedLoad {
            leader,
            header,
            blocks,
        });
        pos = p;
    }

    let trailer = &bytes[pos..];
    assert!(trailer.iter().all(|&b| b == 0x00), "trailer not all 0x00");
    Tape {
        tones: 0,
        loads,
        trailer: trailer.len(),
    }
}

/// Full pipeline: WAV → samples → bits → loads. `sig` is the expected
/// (zero, one, tone) width triple for the encoder settings under test.
fn decode_wav(wav: &[u8], sig: Sig) -> Tape {
    let (_, _, _, samples) = parse_wav(wav);
    let (tones, bytes) = decode_samples(&samples, sig);
    let mut tape = parse_stream(&bytes);
    tape.tones = tones;
    tape
}

/// The default Supercharger encoder settings: speed 0, 44kHz ->
/// (15, 21) samples per bit, 51-sample clearing tone.
const STD_SIG: Sig = Sig {
    zero: 15,
    one: 21,
    tone: 51,
};

/// The default Cuttle Cart encoder settings: speed 1 -> (6, 10).
const CC_SIG: Sig = Sig {
    zero: 6,
    one: 10,
    tone: 51,
};

/// ROM of `size` bytes with a deterministic pattern (every page contains
/// all 256 byte values, so no page is ever blank-packed), entry vector set
/// to $f000 in the trailer.
fn test_rom(size: usize) -> Vec<u8> {
    let mut rom: Vec<u8> = (0..size)
        .map(|i| (i as u8).wrapping_mul(37) ^ (i >> 8) as u8)
        .collect();
    let n = rom.len();
    rom[n - 4] = 0x00;
    rom[n - 3] = 0xf0;
    rom
}

fn expected_bank_byte(size: usize, fp: usize) -> u8 {
    let init_bank = match size {
        2048 => 2,
        4096 => 1,
        6144 => 0,
        _ => unreachable!(),
    };
    (fp % 8 * 4 + fp / 8 + init_bank) as u8
}

fn write_file(path: &std::path::Path, data: &[u8]) {
    std::fs::write(path, data).unwrap();
}

// ------------------------------------------------------------------ tests

#[test]
fn validate_accepts_supported_sizes() {
    let dir = std::env::temp_dir().join(format!("sc-val-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for n in [2048usize, 4096, 6144, 8448, 32767] {
        let p = dir.join(format!("ok{}.bin", n));
        write_file(&p, &vec![0u8; n]);
        assert!(validate(&p).is_ok(), "size {}", n);
    }
    for n in [0usize, 100, 2047, 2049, 8192, 12288, 65536] {
        let p = dir.join(format!("bad{}.bin", n));
        write_file(&p, &vec![0u8; n]);
        assert!(
            matches!(validate(&p), Err(ValidateError::BadSize)),
            "size {}",
            n
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn options_defaults_match_makewav() {
    // note: 2K images with a start address below $F800 (like this fixture's
    // $F000) get control $09 through makewav's CommaVid quirk, not $1D
    for (size, config) in [(2048usize, 0x09u8), (4096, 0x1d), (6144, 0x0d)] {
        let rom = test_rom(size);
        let opts = Options::for_rom(&rom).unwrap();
        assert_eq!(opts.entry, 0xf000, "entry from trailer, size {}", size);
        assert_eq!(opts.config_byte, config, "config, size {}", size);
        assert_eq!(opts.progress_speed, None, "speed uses the formula");
        assert_eq!(opts.multiload, 0);
        assert!(opts.pack_blank_pages);
        assert_eq!(opts.speed, 0, "Supercharger default speed");
    }
}

#[test]
fn speed_formula_values() {
    // makewav's formula on full images reproduces the documented speed bytes
    for (size, speed) in [(2048usize, 0x0161u16), (4096, 0x01c3), (6144, 0x0224)] {
        let rom = test_rom(size);
        let opts = Options::for_rom(&rom).unwrap();
        let mut wav = Vec::new();
        let report = convert(&rom, &opts, &mut wav).unwrap();
        assert_eq!(report.progress_speed, speed, "size {}", size);
        let tape = decode_wav(&wav, STD_SIG);
        assert_eq!(
            u16::from_le_bytes([tape.loads[0].header[6], tape.loads[0].header[7]]),
            speed
        );
    }
}

#[test]
fn converts_all_supported_sizes() {
    for size in [2048usize, 4096, 6144] {
        let rom = test_rom(size);
        let opts = Options::for_rom(&rom).unwrap();
        let mut wav = Vec::new();
        let report = convert(&rom, &opts, &mut wav).unwrap();

        let tape = decode_wav(&wav, STD_SIG);
        assert_eq!(tape.loads.len(), 1);
        assert!(tape.tones >= 80, "clearing tone ~0.1s: {}", tape.tones);
        assert!(tape.loads[0].leader >= 256);
        assert!(tape.trailer > 0);
        let header = tape.loads[0].header;

        assert_eq!(u16::from_le_bytes([header[0], header[1]]), 0xf000);
        assert_eq!(header[2], opts.config_byte);
        assert_eq!(header[3] as usize, size / 256, "block count, size {}", size);
        assert_eq!(header[5], 0x00, "multiload");
        assert_eq!(report.blocks.len(), size / 256);

        for (fp, (bank_byte, checksum, data)) in tape.loads[0].blocks.iter().enumerate() {
            assert_eq!(
                *bank_byte,
                expected_bank_byte(size, fp),
                "page {} bank byte",
                fp
            );
            assert_eq!(data, &rom[fp * 256..fp * 256 + 256], "page {} data", fp);
            assert_eq!(*checksum, report.blocks[fp].checksum);
            assert_eq!(report.blocks[fp].file_page as usize, fp);
        }
    }
}

#[test]
fn raw_stream_decodes_from_wav_exactly() {
    // invariant across encoder configurations: the tone-decoded WAV
    // bitstream is byte-identical to the raw stream written by convert_raw
    for (waveform, speed, format, sig) in [
        (Waveform::Sine, 1, Format::Mono44, CC_SIG),
        (Waveform::Square, 1, Format::Mono44, CC_SIG),
        (
            Waveform::Square,
            0,
            Format::Mono44,
            Sig {
                zero: 15,
                one: 21,
                tone: 51,
            },
        ),
        (
            Waveform::Sine,
            4,
            Format::Mono44,
            Sig {
                zero: 4,
                one: 7,
                tone: 51,
            },
        ),
        (
            Waveform::Square,
            1,
            Format::Mono22,
            Sig {
                zero: 3,
                one: 7,
                tone: 26,
            },
        ),
        (
            Waveform::Sine,
            2,
            Format::Stereo44,
            Sig {
                zero: 5,
                one: 8,
                tone: 51,
            },
        ),
    ] {
        let rom = test_rom(6144);
        let mut opts = Options::for_rom(&rom).unwrap();
        opts.waveform = waveform;
        opts.speed = speed;
        opts.format = format;
        let mut raw = Vec::new();
        convert_raw(&rom, &opts, &mut raw).unwrap();
        let mut wav = Vec::new();
        convert(&rom, &opts, &mut wav).unwrap();
        let (_, hz, _, samples) = parse_wav(&wav);
        let (_, bytes) = decode_samples(&samples, sig);
        assert_eq!(bytes, raw, "{:?}/{}/{:?}", waveform, speed, format);
        assert_eq!(
            hz,
            match format {
                Format::Mono22 => 22050,
                _ => 44100,
            }
        );
    }
}

#[test]
fn bit_lengths_override_speed() {
    let rom = test_rom(4096);
    let mut opts = Options::for_rom(&rom).unwrap();
    opts.zero_bit_len = Some(9);
    opts.one_bit_len = Some(14);
    let mut wav = Vec::new();
    convert(&rom, &opts, &mut wav).unwrap();
    decode_wav(
        &wav,
        Sig {
            zero: 9,
            one: 14,
            tone: 51,
        },
    );

    for bad in [0u8, 81, 200] {
        opts.zero_bit_len = Some(bad);
        let mut wav = Vec::new();
        assert!(matches!(
            convert(&rom, &opts, &mut wav),
            Err(ConvertError::BadBitLength(v)) if v == bad
        ));
    }
}

#[test]
fn volume_scales_amplitude() {
    let rom = test_rom(2048);
    let peak = |volume: Option<u8>| {
        let mut opts = Options::for_rom(&rom).unwrap();
        opts.volume = volume;
        let mut wav = Vec::new();
        convert(&rom, &opts, &mut wav).unwrap();
        let (_, _, _, samples) = parse_wav(&wav);
        let mean = samples.iter().map(|&s| s as u64).sum::<u64>() / samples.len() as u64;
        samples
            .iter()
            .map(|&s| (s as i64 - mean as i64).unsigned_abs())
            .max()
            .unwrap()
    };
    let full = peak(None);
    let half = peak(Some(5));
    let tenth = peak(Some(1));
    assert!(full > half && half > tenth, "{} {} {}", full, half, tenth);
    assert!(full > 100, "default amplitude near full scale: {}", full);
    // and a quiet tape still decodes
    let mut opts = Options::for_rom(&rom).unwrap();
    opts.volume = Some(1);
    let mut wav = Vec::new();
    convert(&rom, &opts, &mut wav).unwrap();
    decode_wav(&wav, STD_SIG);
}

#[test]
fn tone_lengths_are_configurable() {
    let rom = test_rom(2048);
    let leader_len = |hsec: f32| {
        let mut opts = Options::for_rom(&rom).unwrap();
        opts.header_seconds = hsec;
        let mut wav = Vec::new();
        convert(&rom, &opts, &mut wav).unwrap();
        decode_wav(&wav, STD_SIG).loads[0].leader
    };
    let one = leader_len(1.0);
    let two = leader_len(2.0);
    assert!(two >= one * 2 - 4, "2s leader ~doubles: {} vs {}", one, two);

    let tones = |csec: f32| {
        let mut opts = Options::for_rom(&rom).unwrap();
        opts.clearing_seconds = csec;
        let mut wav = Vec::new();
        convert(&rom, &opts, &mut wav).unwrap();
        decode_wav(&wav, STD_SIG).tones
    };
    assert!(tones(0.2) >= tones(0.1) * 2 - 4);
}

#[test]
fn blank_page_packing() {
    // 6K image with pages 2 (all zero) and 9 (all 0xff) left uniform
    let mut rom = test_rom(6144);
    for i in 0..256 {
        rom[2 * 256 + i] = 0x00;
        rom[9 * 256 + i] = 0xff;
    }
    let opts = Options::for_rom(&rom).unwrap();
    let mut wav = Vec::new();
    let report = convert(&rom, &opts, &mut wav).unwrap();

    assert_eq!(report.packed_pages, 2);
    assert!(!report.entry_page_packed);
    assert_eq!(report.block_count, 22);

    let tape = decode_wav(&wav, STD_SIG);
    assert_eq!(tape.loads[0].header[3], 22);
    assert_eq!(tape.loads[0].blocks.len(), 22);

    // emitted pages carry their absolute file-page bank bytes in order
    let emitted: Vec<usize> = (0..24).filter(|&fp| fp != 2 && fp != 9).collect();
    for (i, ((bank_byte, _, data), &fp)) in tape.loads[0].blocks.iter().zip(&emitted).enumerate() {
        assert_eq!(
            *bank_byte,
            expected_bank_byte(6144, fp),
            "block {} (page {})",
            i,
            fp
        );
        assert_eq!(data, &rom[fp * 256..fp * 256 + 256]);
    }

    // speed follows the emitted count: 22 pages -> hi 2, lo 22*256/21-256=12
    assert_eq!(report.progress_speed, 0x020c);
}

#[test]
fn packing_can_be_disabled() {
    let mut rom = test_rom(4096);
    for i in 0..256 {
        rom[3 * 256 + i] = 0x00;
    }
    let mut opts = Options::for_rom(&rom).unwrap();
    opts.pack_blank_pages = false;
    let mut wav = Vec::new();
    let report = convert(&rom, &opts, &mut wav).unwrap();
    assert_eq!(report.packed_pages, 0);
    assert_eq!(report.block_count, 16);
}

#[test]
fn entry_page_packing_is_flagged() {
    // a uniform final page holds the reset vector: packing it away is
    // almost certainly fatal, so the report must flag it
    let mut rom = test_rom(2048);
    for i in 0..256 {
        rom[7 * 256 + i] = 0xff;
    }
    let opts = Options::for_rom(&rom).unwrap();
    let mut wav = Vec::new();
    let report = convert(&rom, &opts, &mut wav).unwrap();
    assert!(report.entry_page_packed);
    assert!(format!("{}", report).contains("warning"));
}

#[test]
fn fully_blank_rom_emits_zero_blocks() {
    let rom = vec![0u8; 4096];
    let opts = Options::for_rom(&rom).unwrap();
    let mut wav = Vec::new();
    let report = convert(&rom, &opts, &mut wav).unwrap();
    assert_eq!(report.block_count, 0);
    let tape = decode_wav(&wav, STD_SIG);
    assert_eq!(tape.loads[0].header[3], 0);
    assert!(tape.loads[0].blocks.is_empty());
}

#[test]
fn header_overrides() {
    let rom = test_rom(4096);
    let mut opts = Options::for_rom(&rom).unwrap();
    opts.entry = 0xd123;
    opts.config_byte = 0x09;
    opts.multiload = 0x07;
    opts.progress_speed = Some(0xbeef);
    let mut wav = Vec::new();
    convert(&rom, &opts, &mut wav).unwrap();

    let h = decode_wav(&wav, STD_SIG).loads[0].header;
    assert_eq!(u16::from_le_bytes([h[0], h[1]]), 0xd123);
    assert_eq!(h[2], 0x09);
    assert_eq!(h[5], 0x07);
    assert_eq!(u16::from_le_bytes([h[6], h[7]]), 0xbeef);
}

#[test]
fn convert_rejects_bad_sizes() {
    let rom4k = test_rom(4096);
    let opts = Options::for_rom(&rom4k).unwrap();
    let mut wav = Vec::new();
    for n in [100usize, 768, 2049, 8192] {
        assert!(matches!(
            convert(&vec![0u8; n], &opts, &mut wav),
            Err(ConvertError::UnsupportedSize(m)) if m == n
        ));
    }
}

#[test]
fn sc_2k_commavid_quirk() {
    // a 2K image whose byte $7FD is < $F8 gets control $09, not $1D
    let mut rom = test_rom(2048);
    rom[0x7fd] = 0x10;
    assert_eq!(Options::for_rom(&rom).unwrap().config_byte, 0x09);
    rom[0x7fd] = 0xf8;
    assert_eq!(Options::for_rom(&rom).unwrap().config_byte, 0x1d);
}

// -------------------------------------------------------------- embedded

/// Builds an 8448-byte Stella-style image around a 6K raw ROM: data, pad,
/// 8-byte tape header at 8192, bank byte table at 8208.
fn make_8448(rom6k: &[u8], entry: u16, control: u8, fpc: u8, multi: u8) -> Vec<u8> {
    let mut img = vec![0u8; 8448];
    img[..6144].copy_from_slice(rom6k);
    img[8192] = entry as u8;
    img[8193] = (entry >> 8) as u8;
    img[8194] = control;
    img[8195] = fpc;
    img[8197] = multi;
    for i in 0..24 {
        // permuted bank table: reverse file-page order within the banks
        img[8208 + i] = supercharge_test_bank(i);
    }
    img
}

fn supercharge_test_bank(fp: usize) -> u8 {
    // deliberately not the raw formula: high bit set on odd pages, so a test
    // can tell file-table bytes from recomputed ones
    let base = (fp % 8 * 4 + fp / 8) as u8;
    if fp % 2 == 1 {
        base | 0x80
    } else {
        base
    }
}

#[test]
fn embedded_8448_uses_container_fields() {
    let rom6k = test_rom(6144);
    let img = make_8448(&rom6k, 0xd000, 0x0d, 24, 0x33);

    let opts = Options::for_rom(&img).unwrap();
    assert_eq!(opts.entry, 0xd000, "entry from container");
    assert_eq!(opts.config_byte, 0x0d);
    assert_eq!(opts.multiload, 0x33, "multiload from container");

    let mut wav = Vec::new();
    convert(&img, &opts, &mut wav).unwrap();
    let tape = decode_wav(&wav, STD_SIG);
    let load = &tape.loads[0];
    assert_eq!(u16::from_le_bytes([load.header[0], load.header[1]]), 0xd000);
    assert_eq!(load.header[5], 0x33);
    assert_eq!(load.header[3], 24);
    for (fp, (bank, _, data)) in load.blocks.iter().enumerate() {
        assert_eq!(
            *bank,
            supercharge_test_bank(fp),
            "bank byte from table, page {}",
            fp
        );
        assert_eq!(data, &rom6k[fp * 256..fp * 256 + 256]);
    }
}

#[test]
fn embedded_overrides_apply() {
    let rom6k = test_rom(6144);
    let img = make_8448(&rom6k, 0xd000, 0x0d, 24, 0x33);
    let mut opts = Options::for_rom(&img).unwrap();
    opts.entry = 0xf111;
    opts.config_byte = 0x1d;
    let mut wav = Vec::new();
    convert(&img, &opts, &mut wav).unwrap();
    let h = decode_wav(&wav, STD_SIG).loads[0].header;
    assert_eq!(u16::from_le_bytes([h[0], h[1]]), 0xf111);
    assert_eq!(h[2], 0x1d);
}

#[test]
fn embedded_rejects_bad_containers() {
    let rom6k = test_rom(6144);
    let mut img = make_8448(&rom6k, 0xd000, 0x0d, 25, 0);
    assert!(matches!(
        Options::for_rom(&img),
        Err(ConvertError::InvalidContainer(_))
    ));
    img[8195] = 24;
    assert!(Options::for_rom(&img).is_ok());
}

// -------------------------------------------------------------- chaining

#[test]
fn chained_loads() {
    let rom_a = test_rom(4096);
    let rom_b = test_rom(2048);
    let opts_a = Options::for_rom(&rom_a).unwrap();
    let mut opts_b = Options::for_rom(&rom_b).unwrap();
    opts_b.multiload = 1;

    let loads = [
        Load::new(&rom_a, opts_a.clone()),
        Load::new(&rom_b, opts_b.clone()),
    ];
    let mut wav = Vec::new();
    let reports = convert_multi(&loads, &mut wav).unwrap();
    assert_eq!(reports.len(), 2);

    let tape = decode_wav(&wav, STD_SIG);
    assert_eq!(tape.loads.len(), 2, "two loads on the tape");
    assert_eq!(tape.loads[0].header[3], 16);
    assert_eq!(tape.loads[1].header[3], 8);
    assert_eq!(tape.loads[1].header[5], 1, "second load multiload");

    // chained loads are separated by ~3x the leader of a single load
    let single_leader = tape.loads[0].leader;
    assert!(
        tape.loads[1].leader >= single_leader * 3 - 8,
        "separator leader: {} vs {}",
        tape.loads[1].leader,
        single_leader
    );
    // one trailer, at the very end
    assert!(tape.trailer > 0);
    // data integrity of both loads
    for (fp, (_, _, data)) in tape.loads[0].blocks.iter().enumerate() {
        assert_eq!(data, &rom_a[fp * 256..fp * 256 + 256]);
    }
    for (fp, (_, _, data)) in tape.loads[1].blocks.iter().enumerate() {
        assert_eq!(data, &rom_b[fp * 256..fp * 256 + 256]);
    }

    // the raw stream carries the same chain
    let mut raw = Vec::new();
    tapepath::convert_raw_multi(&loads, &mut raw).unwrap();
    let (_, _, _, samples) = parse_wav(&wav);
    let (_, bytes) = decode_samples(&samples, STD_SIG);
    assert_eq!(bytes, raw);
}

// ---------------------------------------------------------- cuttle cart

#[test]
fn cuttle_cart_bank_modes() {
    // F8: 8K, control 0xC6, start vector at page 15 offset $FC
    let mut rom8k: Vec<u8> = (0..8192)
        .map(|i| (i as u8).wrapping_mul(53) ^ (i >> 8) as u8)
        .collect();
    rom8k[15 * 256 + 0xfc] = 0x34;
    rom8k[15 * 256 + 0xfd] = 0xf2;
    let mode = BankMode::by_name("f8").unwrap();
    let opts = Options::for_rom_cc(&rom8k, Some(mode)).unwrap();
    assert_eq!(opts.config_byte, 0xc6);
    assert_eq!(opts.entry, 0xf234);

    let mut wav = Vec::new();
    let report = convert(&rom8k, &opts, &mut wav).unwrap();
    assert_eq!(report.blocks.len(), 32);
    let tape = decode_wav(&wav, CC_SIG);
    assert_eq!(tape.loads[0].header[3], 32);
    assert_eq!(
        u16::from_le_bytes([tape.loads[0].header[0], tape.loads[0].header[1]]),
        0xf234
    );
    // first bank group: bytes < 0x20
    assert!(tape.loads[0].blocks[0].0 < 0x20);

    // 12K image without -b defaults to the first matching mode (FA)
    let rom12k = vec![1u8; 12288];
    let mut opts12 = Options::for_rom_cc(&rom12k, None).unwrap();
    assert_eq!(opts12.speed, 1, "Cuttle Cart default speed");
    opts12.pack_blank_pages = false;
    assert_eq!(opts12.config_byte, 0xe0, "FA control byte");
    let mut wav = Vec::new();
    convert(&rom12k, &opts12, &mut wav).unwrap();
    let tape = decode_wav(&wav, CC_SIG);
    // page 32+ carries the 32s wrap of the generalized formula
    assert_eq!(
        tape.loads[0].blocks[32].0 & 0xe0,
        0x20,
        "page 32 in second wrap group"
    );

    // size/mode mismatch is an error
    assert!(matches!(
        Options::for_rom_cc(&rom8k, BankMode::by_name("F4")),
        Err(ConvertError::BadBankModeSize { .. })
    ));
    // 8K on the Supercharger target is rejected
    assert!(matches!(
        Options::for_rom(&rom8k),
        Err(ConvertError::UnsupportedSize(8192))
    ));
}

#[test]
fn bank_byte_matches_original_4k_algorithm() {
    let expected: Vec<u8> = (0..16)
        .map(|block| {
            let mut page = block * 4 + 1;
            if page > 0x1f {
                page -= 0x1f;
            }
            page
        })
        .collect();
    let actual: Vec<u8> = (0..16).map(|fp| expected_bank_byte(4096, fp)).collect();
    assert_eq!(expected, actual);
    assert_eq!(
        expected,
        vec![1, 5, 9, 13, 17, 21, 25, 29, 2, 6, 10, 14, 18, 22, 26, 30]
    );
    let actual6k: Vec<u8> = (0..24).map(|fp| expected_bank_byte(6144, fp)).collect();
    assert_eq!(
        actual6k,
        vec![
            0, 4, 8, 12, 16, 20, 24, 28, 1, 5, 9, 13, 17, 21, 25, 29, 2, 6, 10, 14, 18, 22, 26, 30
        ]
    );
    let actual2k: Vec<u8> = (0..8).map(|fp| expected_bank_byte(2048, fp)).collect();
    assert_eq!(actual2k, vec![2, 6, 10, 14, 18, 22, 26, 30]);
}

#[test]
fn random_roms_roundtrip() {
    let mut s = 0x9E3779B97F4A7C15u64;
    let mut next = move || {
        s ^= s >> 12;
        s ^= s << 25;
        s ^= s >> 27;
        (s.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u8
    };
    for size in [2048usize, 4096, 6144] {
        for _ in 0..4 {
            let rom: Vec<u8> = (0..size).map(|_| next()).collect();
            let opts = Options::for_rom(&rom).unwrap();
            let mut wav = Vec::new();
            convert(&rom, &opts, &mut wav).unwrap();
            let tape = decode_wav(&wav, STD_SIG);
            assert_eq!(tape.loads[0].header[3] as usize, size / 256);
            for (fp, (_, _, data)) in tape.loads[0].blocks.iter().enumerate() {
                assert_eq!(data, &rom[fp * 256..fp * 256 + 256]);
            }
        }
    }
}

#[test]
fn widths_are_strictly_bimodal() {
    // the hardware-relevant property: the BIOS discriminates bits purely by
    // cycle width. In the data region every cycle must be one of exactly two
    // widths — verify the signal contains nothing else.
    let rom = test_rom(6144);
    let opts = Options::for_rom(&rom).unwrap();
    let mut wav = Vec::new();
    convert(&rom, &opts, &mut wav).unwrap();
    let (_, _, _, samples) = parse_wav(&wav);
    let mean = samples.iter().map(|&s| s as u64).sum::<u64>() / samples.len() as u64;
    let high = |i: usize| samples[i] as u64 > mean;
    let mut crossings = Vec::new();
    for i in 0..samples.len() {
        if high(i) && (i == 0 || !high(i - 1)) {
            crossings.push(i);
        }
    }
    let mut widths: Vec<usize> = crossings.windows(2).map(|w| w[1] - w[0]).collect();
    widths.push(samples.len() - crossings.last().unwrap());
    let distinct: std::collections::BTreeSet<usize> = widths.into_iter().collect();
    assert_eq!(
        distinct.iter().copied().collect::<Vec<_>>(),
        vec![15, 21, 51]
    );
}

#[test]
fn signal_info_widths_match_theory() {
    // default: Supercharger speed 0, 44kHz -> 15/21 samples at 22.676us
    let rom = test_rom(4096);
    let opts = Options::for_rom(&rom).unwrap();
    let si = signal_info(&opts);
    assert!((si.zero_us - 340.136).abs() < 0.01);
    assert!((si.one_us - 476.190).abs() < 0.01);
    assert!((si.diff_us - 136.054).abs() < 0.01);
    assert!((si.ratio - 1.400).abs() < 0.001);
    // the default sits comfortably above the discriminator floor
    assert!(!si.to_string().contains("floor"));
    // speed 1 restores the tight 6/10 widths at the floor
    let mut opts = Options::for_rom(&rom).unwrap();
    opts.speed = 1;
    let si = signal_info(&opts);
    assert!((si.diff_us - 90.70).abs() < 0.01);
    assert!(si.to_string().contains("at the ~90us discriminator floor"));
}

#[test]
fn signal_info_verdicts() {
    let rom = test_rom(4096);
    // f2 44kHz (5/8): diff 68us is below the floor
    let mut opts = Options::for_rom(&rom).unwrap();
    opts.speed = 2;
    assert!(signal_info(&opts)
        .to_string()
        .contains("below the ~90us discriminator floor"));
    // f0 44kHz (15/21): comfortable, no verdict annotations
    let mut opts = Options::for_rom(&rom).unwrap();
    opts.speed = 0;
    let s = signal_info(&opts).to_string();
    assert!(!s.contains("floor"));
    assert!(!s.contains("attenuation"));
    // spec-optimal custom lengths reproduce commercial widths exactly
    let mut opts = Options::for_rom(&rom).unwrap();
    opts.zero_bit_len = Some(10);
    opts.one_bit_len = Some(15);
    let si = signal_info(&opts);
    assert!((si.zero_us - 226.757).abs() < 0.01);
    assert!((si.one_us - 340.136).abs() < 0.01);
    // 22khz: widths scale with the longer sample period
    let mut opts = Options::for_rom(&rom).unwrap();
    opts.format = Format::Mono22;
    let si = signal_info(&opts);
    assert!((si.diff_us - 181.4).abs() < 0.1);
}

#[test]
fn speed_bytes_ignore_packing_flag() {
    // makewav computes speed from the non-blank page count before applying
    // the -p override; replicated: a pack-disabled tape with blank pages
    // gets the same speed bytes as the packed one
    let mut rom = vec![0u8; 4096];
    for i in 0..256 {
        rom[i] = i as u8; // page 0 non-blank
        rom[4096 - 256 + i] = i as u8; // last page non-blank
    }
    rom[4092] = 0x00;
    rom[4093] = 0xF0;
    let packed = Options::for_rom(&rom).unwrap();
    let mut unpacked = packed.clone();
    unpacked.pack_blank_pages = false;
    let mut w1 = Vec::new();
    let mut w2 = Vec::new();
    let r1 = convert(&rom, &packed, &mut w1).unwrap();
    let r2 = convert(&rom, &unpacked, &mut w2).unwrap();
    // only 2 non-blank pages -> speed formula uses 2 in both cases
    let n = 2u16;
    let hi = n / 21 + 1;
    let lo = n * 256 / 21 - (hi - 1) * 256;
    let expect = (hi << 8) | lo;
    assert_eq!(r1.progress_speed, expect);
    assert_eq!(r2.progress_speed, expect);
    // but the block counts differ: packed emits 2, unpacked emits all 16
    assert_eq!(r1.block_count, 2);
    assert_eq!(r2.block_count, 16);
}

#[test]
fn mb_autodetect_disables_packing() {
    // makewav forces blank pages through under MB even when the mode is
    // auto-detected from the 64K size rather than given with -b
    let mut rom = vec![0u8; 65536];
    rom[4092] = 0x00;
    rom[4093] = 0xF0;
    rom[0] = 1; // one non-blank byte somewhere
    let auto = Options::for_rom_cc(&rom, None).unwrap();
    let explicit = Options::for_rom_cc(&rom, Some(BankMode::by_name("MB").unwrap())).unwrap();
    assert!(!auto.pack_blank_pages, "auto-MB still packs");
    assert!(!explicit.pack_blank_pages);
    // and the conversion emits every page in both cases
    let mut w = Vec::new();
    let r = convert(&rom, &auto, &mut w).unwrap();
    assert_eq!(r.blocks.len(), 256);
    // the count byte wraps to 0 for a full 64K — same as makewav's uchar cast
    assert_eq!(r.block_count, 0);
}

#[test]
fn invalid_volume_rejected() {
    let rom = test_rom(4096);
    let mut opts = Options::for_rom(&rom).unwrap();
    opts.volume = Some(0);
    let mut w = Vec::new();
    assert!(matches!(
        convert(&rom, &opts, &mut w),
        Err(ConvertError::BadVolume(0))
    ));
    opts.volume = Some(11);
    assert!(matches!(
        convert(&rom, &opts, &mut w),
        Err(ConvertError::BadVolume(11))
    ));
    opts.volume = Some(10);
    assert!(convert(&rom, &opts, &mut w).is_ok());
}

#[test]
fn empty_tape_is_an_error_not_a_panic() {
    let mut w = Vec::new();
    assert!(matches!(
        convert_multi(&[], &mut w),
        Err(ConvertError::EmptyTape)
    ));
    assert!(matches!(
        tapepath::convert_raw_multi(&[], &mut w),
        Err(ConvertError::EmptyTape)
    ));
}

#[test]
fn degenerate_bit_lengths_rejected() {
    let rom = test_rom(4096);
    let mut opts = Options::for_rom(&rom).unwrap();
    // sine needs 3+ samples per cycle
    opts.zero_bit_len = Some(2);
    let mut w = Vec::new();
    assert!(matches!(
        convert(&rom, &opts, &mut w),
        Err(ConvertError::SilentBitLength(2))
    ));
    opts.zero_bit_len = Some(1);
    assert!(matches!(
        convert(&rom, &opts, &mut w),
        Err(ConvertError::SilentBitLength(1))
    ));
    // 3 is the shortest valid sine cycle
    opts.zero_bit_len = Some(3);
    assert!(convert(&rom, &opts, &mut w).is_ok());
    // square tolerates 2 but not 1
    opts.waveform = Waveform::Square;
    opts.zero_bit_len = Some(1);
    assert!(matches!(
        convert(&rom, &opts, &mut w),
        Err(ConvertError::SilentBitLength(1))
    ));
    opts.zero_bit_len = Some(2);
    assert!(convert(&rom, &opts, &mut w).is_ok());
}

#[test]
fn embedded_container_roundtrip() {
    // 8448-byte image: 8K data + embedded tape header at 0x2000 and the
    // 24-entry bank table at 0x2010. The emitted tape must carry the
    // embedded entry/control/multiload verbatim and the bank bytes in
    // table order.
    let mut rom = test_rom(8448);
    rom[0x2000] = 0x23; // entry $F123
    rom[0x2001] = 0xF1;
    rom[0x2002] = 0x0d; // control
    rom[0x2003] = 24; // page count: the bank table maximum
    rom[0x2004] = 0x00; // checksum slot (recomputed on tape)
    rom[0x2005] = 0x42; // multiload byte
    rom[0x2006] = 0x00; // speed slots (formula overrides)
    rom[0x2007] = 0x00;
    // non-monotonic bank table so order is observable
    for i in 0..24 {
        rom[0x2010 + i] = [7u8, 0, 5, 1, 3, 2][i % 6];
    }
    let mut wav = Vec::new();
    convert(&rom, &Options::for_rom(&rom).unwrap(), &mut wav).unwrap();
    let tape = decode_wav(&wav, STD_SIG);
    let h = tape.loads[0].header;
    assert_eq!(h[0], 0x23, "embedded entry lo on tape");
    assert_eq!(h[1], 0xF1, "embedded entry hi on tape");
    assert_eq!(h[2], 0x0d, "embedded control on tape");
    assert_eq!(h[3], 24, "embedded page count on tape");
    assert_eq!(h[5], 0x42, "embedded multiload byte on tape");
    assert_eq!(
        h.iter().fold(0u8, |a, b| a.wrapping_add(*b)),
        0x55,
        "all 8 header bytes sum to 0x55"
    );
    assert_eq!(tape.loads[0].blocks.len(), 24);
    for (i, (bank, _, _)) in tape.loads[0].blocks.iter().enumerate() {
        assert_eq!(*bank, [7u8, 0, 5, 1, 3, 2][i % 6], "bank byte {}", i);
    }
}

#[test]
fn embedded_container_rejects_inconsistent() {
    // makewav accepts any embedded page count and then reads pageList[page]
    // out of bounds for page >= 24 (and zero-fill pages beyond the file);
    // both produce malformed tapes, so we reject at construction instead.
    let mut rom = test_rom(8448);
    rom[0x2003] = 25; // beyond the 24-entry bank table
    assert!(matches!(
        Options::for_rom(&rom),
        Err(ConvertError::InvalidContainer(_))
    ));
    rom[0x2003] = 24;
    assert!(Options::for_rom(&rom).is_ok());
    // count within the table but exceeding the file's data pages:
    // 8448 bytes hold 33 pages, so 24 always fits; use a truncated image
    // where the count outruns the data
    let mut short = test_rom(8448);
    short[0x2003] = 24;
    short.truncate(7000); // not a valid size at all -> unsupported, sanity anchor
    assert!(matches!(
        Options::for_rom(&short),
        Err(ConvertError::UnsupportedSize(7000))
    ));
}

// ------------------------------------------------------- makewav parity

#[test]
fn leader_counts_match_makewav() {
    // makewav emits hlength-1 leader bytes where hlength =
    // floor(header_seconds * bytes_per_second); verified byte-for-byte
    // against the compiled original. speed 0 @44k: bps = 44100/36/4 = 306
    // -> hlength 306 -> 305 leader bytes; speed 1: bps 689 -> 688.
    let rom = test_rom(4096);
    let leader_of = |opts: &Options| {
        let mut raw = Vec::new();
        convert_raw(&rom, opts, &mut raw).unwrap();
        raw.iter().position(|&b| b != 0x55).unwrap()
    };
    let opts = Options::for_rom(&rom).unwrap();
    assert_eq!(opts.speed, 0);
    assert_eq!(leader_of(&opts), 305);
    assert_eq!(
        leader_of(&Options {
            speed: 1,
            ..opts.clone()
        }),
        688
    );
    // -H2 at speed 1: hlength = floor(2*689) = 1378 -> 1377
    assert_eq!(
        leader_of(&Options {
            speed: 1,
            header_seconds: 2.0,
            ..opts.clone()
        }),
        1377
    );
    // tiny -H still meets the 256-byte sync floor (makewav would emit
    // fewer and produce an unsyncable tape — our floor is deliberate)
    assert_eq!(
        leader_of(&Options {
            header_seconds: 0.1,
            ..opts.clone()
        }),
        256
    );
}

#[test]
fn chained_leader_is_separator_plus_leader() {
    // makewav's separator loop bound is header_seconds*bps*2 ->
    // ceil(B)-1 bytes, then the next load's own hlength-1 leader.
    // speed 0 @44k: sep = ceil(612)-1 = 611, own = 305 -> 916 total.
    let rom = test_rom(4096);
    let opts = Options::for_rom(&rom).unwrap();
    let loads = [
        Load::new(&rom, opts.clone()),
        Load::new(
            &rom,
            Options {
                multiload: 1,
                ..opts.clone()
            },
        ),
    ];
    let raw = {
        let mut w = Vec::new();
        convert_raw_multi(&loads, &mut w).unwrap();
        w
    };
    // a sync byte is a 0x54 preceded by a >=256-byte run of 0x55s; page
    // data can't fake that on this fixture
    let mut runs = Vec::new();
    for i in 256..raw.len() {
        if raw[i] == 0x54 {
            let mut j = i;
            while j > 0 && raw[j - 1] == 0x55 {
                j -= 1;
            }
            if i - j >= 256 {
                runs.push(i - j);
            }
        }
    }
    assert_eq!(runs, vec![305, 916], "leader runs before each sync");
}

#[test]
fn cc_auto_detect_uses_bank_heuristic() {
    // makewav's auto-detection: on 8K/16K/32K images without -b, if any
    // 4K bank's first page isn't uniform-fill of rom[0] the image is
    // treated as banked and gets the non-SC mode (28/46/F4).
    let mut rom8k: Vec<u8> = (0..8192)
        .map(|i| (i as u8).wrapping_mul(53) ^ (i >> 8) as u8)
        .collect();
    let opts = Options::for_rom_cc(&rom8k, None).unwrap();
    assert_eq!(opts.bank_mode, None);
    assert_eq!(opts.config_byte, 0xd6, "auto 8K -> mode 28");

    // an "unbanked-looking" image (every bank's first page uniform)
    // keeps the first-match SC variant
    for b in rom8k.as_chunks_mut::<4096>().0 {
        b[..256].fill(0x42);
    }
    rom8k[0] = 0x42;
    let opts = Options::for_rom_cc(&rom8k, None).unwrap();
    assert_eq!(opts.config_byte, 0xf6, "uniform 8K -> mode 28SC");

    // same heuristic at 16K/32K
    for (size, banked, flat) in [
        (16384usize, 0x54u8, 0x74u8), // 46 vs 46SC
        (32768, 0xc2, 0xe2),          // F4 vs F4SC
    ] {
        let mut rom: Vec<u8> = (0..size)
            .map(|i| (i as u8).wrapping_mul(29) ^ (i >> 8) as u8)
            .collect();
        assert_eq!(
            Options::for_rom_cc(&rom, None).unwrap().config_byte,
            banked,
            "auto {}K -> non-SC mode",
            size / 1024
        );
        for b in rom.as_chunks_mut::<4096>().0 {
            b[..256].fill(0x42);
        }
        rom[0] = 0x42;
        assert_eq!(
            Options::for_rom_cc(&rom, None).unwrap().config_byte,
            flat,
            "uniform {}K -> SC mode",
            size / 1024
        );
        // an explicit -b always wins over the heuristic
        let sc_name = match size {
            16384 => "46SC",
            _ => "F4SC",
        };
        let opts = Options::for_rom_cc(&rom, BankMode::by_name(sc_name)).unwrap();
        assert_eq!(opts.config_byte, flat);
    }
}

#[test]
fn bad_seconds_rejected() {
    let rom = test_rom(4096);
    let opts = Options::for_rom(&rom).unwrap();
    let mut w = Vec::new();
    for bad in [0.0f32, -1.0, f32::NAN, f32::INFINITY, 10.5] {
        let o = Options {
            header_seconds: bad,
            ..opts.clone()
        };
        assert!(matches!(
            convert(&rom, &o, &mut w),
            Err(ConvertError::BadSeconds("header", _))
        ));
        let o = Options {
            clearing_seconds: bad,
            ..opts.clone()
        };
        assert!(matches!(
            convert(&rom, &o, &mut w),
            Err(ConvertError::BadSeconds("clearing", _))
        ));
    }
    // boundary values still work
    for ok in [0.01f32, 1.0, 10.0] {
        let o = Options {
            header_seconds: ok,
            clearing_seconds: ok,
            ..opts.clone()
        };
        assert!(convert(&rom, &o, &mut w).is_ok());
    }
    // and the chained path must error cleanly too — the separator/leader
    // arithmetic saturates before validation rejects the value
    let bad = Options {
        header_seconds: f32::INFINITY,
        ..opts.clone()
    };
    let loads = [Load::new(&rom, opts.clone()), Load::new(&rom, bad)];
    assert!(matches!(
        convert_multi(&loads, &mut w),
        Err(ConvertError::BadSeconds("header", _))
    ));
}

#[test]
fn mb_never_packs_blank_pages() {
    // deliberate divergence: makewav disables packing only for
    // auto-detected MB (explicit -bMB still packs, emitting an
    // incomplete 64K map). We disable packing for MB either way.
    let mut rom = vec![0u8; 65536];
    rom[0] = 1;
    rom[4092] = 0x00;
    rom[4093] = 0xF0;
    let auto = Options::for_rom_cc(&rom, None).unwrap();
    let explicit = Options::for_rom_cc(&rom, Some(BankMode::by_name("MB").unwrap())).unwrap();
    assert!(!auto.pack_blank_pages);
    assert!(!explicit.pack_blank_pages);
}
