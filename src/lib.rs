//! tapepath — turn Atari 2600 ROM images into audio for the Starpath
//! Supercharger and Cuttle Cart tape interfaces.
//!
//! The Supercharger (1982) loads games from cassette tape: an audio cable
//! from any sound source to the cartridge, the cartridge's boot ROM reads
//! the audio, bits come back as pulses in cartridge RAM. tapepath encodes
//! a ROM image into that audio — a WAV file you can play over speakers,
//! a headphone jack, or an emulator's soundload interface. [`convert`]
//! writes WAV audio; [`convert_raw`] writes the underlying tape byte
//! stream instead (the bits before tone encoding).
//!
//! ```no_run
//! let rom = std::fs::read("game.bin").unwrap();
//! let opts = tapepath::Options::for_rom(&rom).unwrap();
//! let mut wav = std::fs::File::create("game.wav").unwrap();
//! let report = tapepath::convert(&rom, &opts, &mut wav).unwrap();
//! println!("{}", report.summary());
//! ```
//!
//! Feature set: tape speeds 0-4 plus custom bit lengths, sine or square
//! waves, 22/44.1kHz mono and 44.1kHz 16-bit stereo, blank-page packing,
//! all 35 Cuttle Cart bankswitch modes to 64K, multiload chaining,
//! embedded-header tape containers (8448/32767 bytes), and Cheetah-format
//! cheat codes applied at conversion time.
//!
//! Tape layout:
//!   clearing tone | leader (0x55) | 0x54 sync | 8-byte header | pages | trailer
//!
//! The clearing tone plays only at tape start. Every load — including each
//! subsequent load of a `+`-chained multiload tape — is:
//!   leader(0x55) + 0x54
//!   + [startlo, starthi, control, count, checksum, multiload, speedlo, speedhi]
//!   + per emitted page: [bank&page byte, checksum, 256 data bytes]
//!
//! Chained loads are separated by makewav's separator run of 0x55 bytes
//! (~2x the per-load leader) followed by the load's own leader; the tape
//! ends with a 0.5s run of 0x00 bytes.
//!
//! # Provenance
//!
//! A Rust port of JetSetIlly's `supercharge` Go package
//! <https://github.com/JetSetIlly/supercharge>, extended with the full
//! feature set of makewav 4.2/5.0 by Bob Colbert
//! <https://github.com/8bitworkshop/makewav>. Every tape-compatible
//! configuration produces output byte-identical to makewav — verified by
//! differential testing against the compiled C original — except where
//! makewav is broken upstream. The divergences, all deliberate:
//!
//! - makewav 5.0's clearing tone is broken upstream: it passes
//!   `&clearingToneLength[khz]` as the sample data, emitting the *length
//!   value* as a constant DC byte — and in stereo mode those raw bytes
//!   misalign every following 4-byte frame. We emit the proper sine.
//! - makewav resets the multiload byte per file, so every chained load
//!   carries the same index; real multiload tapes (and Gopher2600, which
//!   keys captured blocks by it) require it to increment. Ours counts up
//!   from the -m base.
//! - for raw 6144-byte images makewav reads the entry vector from page 0
//!   and emits control 0x1d, which hides bank 1 — incoherent for hardware.
//!   We follow the hardware-consistent scheme: vector from the last page
//!   (bank 3 sits at $F800 in the boot config), control 0x0d.
//! - makewav ends the tape with 0x55 bytes; we use 0x00 like the Go
//!   original (the loader stops after the last page either way).
//! - makewav indexes its 24-entry bank table with the raw page number
//!   (`pg_bank_byte = pageList[page]`, no bounds check): an embedded
//!   container whose page count exceeds 24 reads out of bounds in the C
//!   binary. We reject such containers as invalid.
//! - makewav disables blank-page packing only for *auto-detected* MB
//!   images — its `-b` flag skips that code path entirely, so an explicit
//!   `-bMB` still packs blank pages and emits an incomplete 64K map. We
//!   disable packing for MB either way; packing under MB is incoherent.
//! - two defaults deliberately differ from makewav's CLI: the target
//!   defaults to the Supercharger (makewav: Cuttle Cart) and the waveform
//!   to sine (makewav: square — the Go original's choice). The waveform
//!   is audio-only; tape bytes are identical either way.
//!
//! Smaller upstream-matching behaviors, documented after the audit
//! (2026-12-22) so they don't look like accidents:
//!
//! - the progress-speed bytes derive from the non-blank page count even
//!   when packing is disabled with -p — makewav computes them before the
//!   packing override, and we replicate that byte-for-byte even though the
//!   emitted-block count would be more coherent.
//! - the header block-count byte wraps to 0 for a fully-populated 64K MB
//!   image (256 pages) — same as makewav's unsigned-char cast.
//! - sine peaks at exact sample points (bit lengths divisible by 4, volume
//!   10) saturate to 255 here; makewav's C float-to-uchar cast wraps to 0.
//!   Only reachable with custom -0/-1 lengths; ours is the correct signal.
//! - makewav's -k values above 2 fall through to stereo; same here.
//! - makewav's -i rejects clearing tones <= 0.1s (which rejects its own
//!   default if passed explicitly); we accept any (0,10]s — a shorter
//!   clearing is harmless.
//! - makewav's CRC tables auto-detect known games (CommaVid, Parker
//!   Brothers, Tigervision, Activision, Atari F8, Superchip, M Network)
//!   and override the bankswitch mode; not ported — pass -b for those.

use std::{fmt, fs, io::Write, path::Path};

// ---------------------------------------------------------------- constants

const DEFAULT_HEADER_SECONDS: f32 = 1.0;
const DEFAULT_CLEARING_SECONDS: f32 = 0.1;
const END_TONE_SECONDS: f32 = 0.5;
/// The Supercharger needs >= 256 0x55 bytes to sync (sctech.txt).
const MIN_LEADER: usize = 256;
/// makewav's default amplitude when -v is not given.
const DEFAULT_VOLUME: f64 = 0.98;
/// makewav caps -0/-1 bit lengths at 80 samples.
const MAX_BIT_LEN: u8 = 80;

/// makewav bitLength[speed][khz][bit]: samples per encoded bit cycle.
/// khz index 0 = 22050Hz, 1 = 44100Hz. Speed 1, 44kHz (6/10) reproduces
/// the Go original's waveforms; speed 0 is makewav's Supercharger default.
const BIT_LENGTH: [[[usize; 2]; 2]; 5] = [
    [[5, 9], [15, 21]],
    [[3, 7], [6, 10]],
    [[3, 5], [5, 8]],
    [[3, 5], [4, 8]],
    [[3, 5], [4, 7]],
];
/// Clearing-tone sine cycle length per rate (makewav clearingToneLength).
const CLEARING_LEN: [usize; 2] = [26, 51];

/// In 8448- and 32767-byte images the tape header lives at offset 8192 and
/// the 24-entry bank byte table at 8192+16.
const EMBEDDED_HEADER: usize = 0x2000;
const EMBEDDED_BANK_TABLE: usize = 0x2010;
const MAX_BANK_TABLE: usize = 24;

/// Sizes valid for the Supercharger target (-ts).
const SC_SIZES: [usize; 5] = [2048, 4096, 6144, 8448, 32767];

// ---------------------------------------------------------------- public types

/// Output audio format (makewav -k).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Format {
    /// 22050 Hz, 8-bit mono (-k0)
    Mono22,
    /// 44100 Hz, 8-bit mono (-k1, the default)
    #[default]
    Mono44,
    /// 44100 Hz, 16-bit stereo (-k2)
    Stereo44,
}

impl Format {
    fn rate(self) -> u32 {
        match self {
            Format::Mono22 => 22050,
            _ => 44100,
        }
    }
    /// Index into BIT_LENGTH / CLEARING_LEN: 0 = 22kHz set, 1 = 44kHz set.
    /// Stereo uses the 44kHz set (each sample is then expanded to 4 bytes).
    fn khz_idx(self) -> usize {
        match self {
            Format::Mono22 => 0,
            _ => 1,
        }
    }
}

/// Bit waveform shape (makewav -w).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Waveform {
    /// Square waves — makewav's default (-w0)
    Square,
    /// Sine waves — the Go original's choice, and ours (-w1)
    #[default]
    Sine,
}

/// Tape target (makewav -t). Decides accepted sizes, control bytes, bank
/// defaults, and where the start address is read from.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Target {
    /// Real Supercharger hardware (-ts, the default)
    #[default]
    Supercharger,
    /// Cuttle Cart (-tc): bankswitched ROMs up to 64K, control bytes and
    /// start pages come from [`BANK_MODES`].
    CuttleCart,
}

/// A makewav -b bankswitch mode: control byte, expected ROM size, and the
/// page whose bytes $FC-$FD hold the reset/start vector.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BankMode {
    pub name: &'static str,
    pub control: u8,
    pub file_size: usize,
    pub start_page: usize,
}

/// makewav's bankSwitchList / controlByteList / fileSizeList / startPageList
/// combined, in the same order. CRC auto-detection of known games (makewav's
/// BS_* tables) is not ported; pass -b explicitly for big-ROM modes.
pub const BANK_MODES: &[BankMode] = &[
    BankMode {
        name: "2K",
        control: 0xCA,
        file_size: 2048,
        start_page: 7,
    },
    BankMode {
        name: "CV",
        control: 0xEA,
        file_size: 2048,
        start_page: 7,
    },
    BankMode {
        name: "4K",
        control: 0xC8,
        file_size: 4096,
        start_page: 15,
    },
    BankMode {
        name: "28SC",
        control: 0xF6,
        file_size: 8192,
        start_page: 31,
    },
    BankMode {
        name: "F8SC",
        control: 0xE6,
        file_size: 8192,
        start_page: 15,
    },
    BankMode {
        name: "28",
        control: 0xD6,
        file_size: 8192,
        start_page: 31,
    },
    BankMode {
        name: "F8",
        control: 0xC6,
        file_size: 8192,
        start_page: 15,
    },
    BankMode {
        name: "FE",
        control: 0xCC,
        file_size: 8192,
        start_page: 15,
    },
    BankMode {
        name: "3F",
        control: 0xCE,
        file_size: 8192,
        start_page: 31,
    },
    BankMode {
        name: "E0",
        control: 0xC1,
        file_size: 8192,
        start_page: 31,
    },
    BankMode {
        name: "FA",
        control: 0xE0,
        file_size: 12288,
        start_page: 15,
    },
    BankMode {
        name: "2A",
        control: 0xF0,
        file_size: 12288,
        start_page: 31,
    },
    BankMode {
        name: "3A",
        control: 0x60,
        file_size: 12288,
        start_page: 47,
    },
    BankMode {
        name: "FANR",
        control: 0xC0,
        file_size: 12288,
        start_page: 15,
    },
    BankMode {
        name: "2ANR",
        control: 0xD0,
        file_size: 12288,
        start_page: 31,
    },
    BankMode {
        name: "3ANR",
        control: 0x40,
        file_size: 12288,
        start_page: 47,
    },
    BankMode {
        name: "46SC",
        control: 0x74,
        file_size: 16384,
        start_page: 63,
    },
    BankMode {
        name: "F6SC",
        control: 0xE4,
        file_size: 16384,
        start_page: 15,
    },
    BankMode {
        name: "26SC",
        control: 0xF4,
        file_size: 16384,
        start_page: 31,
    },
    BankMode {
        name: "36SC",
        control: 0x64,
        file_size: 16384,
        start_page: 47,
    },
    BankMode {
        name: "46",
        control: 0x54,
        file_size: 16384,
        start_page: 63,
    },
    BankMode {
        name: "F6",
        control: 0xC4,
        file_size: 16384,
        start_page: 15,
    },
    BankMode {
        name: "26",
        control: 0xD4,
        file_size: 16384,
        start_page: 31,
    },
    BankMode {
        name: "36",
        control: 0x44,
        file_size: 16384,
        start_page: 47,
    },
    BankMode {
        name: "E7",
        control: 0xE3,
        file_size: 16384,
        start_page: 63,
    },
    BankMode {
        name: "E7NR",
        control: 0xC3,
        file_size: 16384,
        start_page: 63,
    },
    BankMode {
        name: "F4SC",
        control: 0xE2,
        file_size: 32768,
        start_page: 15,
    },
    BankMode {
        name: "24SC",
        control: 0xF2,
        file_size: 32768,
        start_page: 31,
    },
    BankMode {
        name: "34SC",
        control: 0x62,
        file_size: 32768,
        start_page: 47,
    },
    BankMode {
        name: "44SC",
        control: 0x72,
        file_size: 32768,
        start_page: 63,
    },
    BankMode {
        name: "F4",
        control: 0xC2,
        file_size: 32768,
        start_page: 15,
    },
    BankMode {
        name: "24",
        control: 0xD2,
        file_size: 32768,
        start_page: 31,
    },
    BankMode {
        name: "34",
        control: 0x42,
        file_size: 32768,
        start_page: 47,
    },
    BankMode {
        name: "44",
        control: 0x52,
        file_size: 32768,
        start_page: 63,
    },
    BankMode {
        name: "MB",
        control: 0xC9,
        file_size: 65536,
        start_page: 15,
    },
];

impl BankMode {
    /// Case-insensitive lookup by makewav mode name.
    pub fn by_name(name: &str) -> Option<BankMode> {
        BANK_MODES
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(name))
            .copied()
    }

    /// The first mode matching `size` — makewav's default when -b is absent.
    fn for_size(size: usize) -> Option<BankMode> {
        BANK_MODES.iter().find(|m| m.file_size == size).copied()
    }
}

/// Everything [`convert`] needs, as produced by [`Options::for_rom`] /
/// [`Options::for_rom_cc`] then optionally overridden field by field.
#[derive(Clone, Debug)]
pub struct Options {
    /// Execution/reset address ($F000 page).
    pub entry: u16,
    /// RAM/ROM configuration + write-enable byte (sctech control byte).
    pub config_byte: u8,
    /// Multiload index byte.
    pub multiload: u8,
    /// Load progress speed. `None` = makewav's formula from emitted pages:
    /// hi = n/21 + 1, lo = n*256/21 - (hi-1)*256 — i.e. $0161 / $01C3 / $0224
    /// for fully-packed 2K / 4K / 6K tapes.
    pub progress_speed: Option<u16>,
    /// Skip pages whose 256 bytes are all identical (makewav packs by
    /// default; -p forces transfer).
    pub pack_blank_pages: bool,
    /// Bit waveform; the Go original is equivalent to `Sine`.
    pub waveform: Waveform,
    /// makewav -f speed level 0..=4. Default follows makewav's per-target
    /// rule: 0 for the Supercharger, 1 for the Cuttle Cart.
    pub speed: u8,
    /// Explicit zero-bit length in samples, 1..=80 (overrides `speed`).
    pub zero_bit_len: Option<u8>,
    /// Explicit one-bit length in samples, 1..=80 (overrides `speed`).
    pub one_bit_len: Option<u8>,
    /// makewav -v level 1..=10 → amplitude factor /10 (None = 0.98).
    pub volume: Option<u8>,
    /// Output audio format.
    pub format: Format,
    /// Header (leader) tone length in seconds; at least 256 0x55 bytes.
    pub header_seconds: f32,
    /// Clearing (start) tone length in seconds.
    pub clearing_seconds: f32,
    /// Hardware target — decides size checks, control bytes, bank mapping.
    pub target: Target,
    /// Required for Cuttle-Cart sizes that don't self-identify (8K-64K);
    /// defaults to the first [`BANK_MODES`] entry matching the size.
    pub bank_mode: Option<BankMode>,
}

// ---------------------------------------------------------------- errors

#[derive(Debug)]
pub enum ValidateError {
    Io(std::io::Error),
    BadSize,
}

impl fmt::Display for ValidateError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ValidateError::Io(e) => write!(f, "{e}"),
            ValidateError::BadSize => {
                write!(f, "file size must be 2048, 4096, 6144, 8448, or 32767")
            }
        }
    }
}

impl std::error::Error for ValidateError {}

impl From<std::io::Error> for ValidateError {
    fn from(e: std::io::Error) -> Self {
        ValidateError::Io(e)
    }
}

/// validate checks the file size only — Supercharger-target sizes.
pub fn validate(rom: impl AsRef<Path>) -> Result<(), ValidateError> {
    let len = fs::metadata(rom)?.len() as usize;
    if SC_SIZES.contains(&len) {
        Ok(())
    } else {
        Err(ValidateError::BadSize)
    }
}

#[derive(Debug)]
pub enum ConvertError {
    Io(std::io::Error),
    /// Size not usable for the selected target.
    UnsupportedSize(usize),
    /// 8448/32767 image whose embedded header is inconsistent.
    InvalidContainer(&'static str),
    /// -b mode whose file_size doesn't match the ROM.
    BadBankModeSize {
        mode: &'static str,
        size: usize,
    },
    /// -0/-1 bit length outside 1..=80.
    BadBitLength(u8),
    /// -v volume outside 1..=10.
    BadVolume(u8),
    /// convert_multi called with no loads.
    EmptyTape,
    /// Bit length too short for the waveform to produce any signal:
    /// sine needs at least 3 samples/cycle, square at least 2 — below
    /// that the tape is physically flat (silence), which is never intent.
    SilentBitLength(u8),
    /// header_seconds/clearing_seconds outside (0, 10] or non-finite —
    /// unbounded values would overflow the stream/sample counts.
    BadSeconds(&'static str, f32),
}

impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ConvertError::Io(e) => write!(f, "{e}"),
            ConvertError::UnsupportedSize(n) => write!(
                f,
                "unsupported ROM size {n} (Supercharger: 2048, 4096, 6144, \
                 8448, 32767; Cuttle Cart: also 8192, 12288, 16384, 32768, \
                 65536 with -b)"
            ),
            ConvertError::InvalidContainer(why) => {
                write!(f, "bad embedded-tape header: {why}")
            }
            ConvertError::BadBankModeSize { mode, size } => write!(
                f,
                "bankswitch mode {mode} is not legal for a {}K ROM",
                size / 1024
            ),
            ConvertError::BadBitLength(v) => {
                write!(f, "bad bit length {v} (must be 1..=80)")
            }
            ConvertError::BadVolume(v) => {
                write!(f, "bad volume {v} (must be 1..=10)")
            }
            ConvertError::EmptyTape => write!(f, "no loads given"),
            ConvertError::SilentBitLength(v) => write!(
                f,
                "bit length {v} produces a flat, silent waveform at this sample rate"
            ),
            ConvertError::BadSeconds(field, v) => {
                write!(f, "bad {field} length {v} (must be finite, > 0 and <= 10)")
            }
        }
    }
}

impl std::error::Error for ConvertError {}

impl From<std::io::Error> for ConvertError {
    fn from(e: std::io::Error) -> Self {
        ConvertError::Io(e)
    }
}

// ---------------------------------------------------------------- layout

struct Embedded {
    entry: u16,
    control: u8,
    multiload: u8,
    page_count: usize,
    /// Bank byte per file page, read from the container's table.
    bank: [u8; MAX_BANK_TABLE],
}

enum Layout {
    /// Raw 2K/4K/6K Supercharger image: sequential pages, formula banks.
    Std { init_bank: u8, pages: usize },
    /// 8448/32767-byte image with embedded header + bank table.
    Embedded(Embedded),
    /// Cuttle Cart bankswitched image: all pages sequential, formula banks
    /// (init_bank = 0), control + vector page from the mode table.
    Bank { mode: BankMode, pages: usize },
}

fn parse_embedded(rom: &[u8]) -> Result<Embedded, ConvertError> {
    let h = &rom[EMBEDDED_HEADER..EMBEDDED_HEADER + 8];
    let page_count = h[3] as usize;
    if page_count > MAX_BANK_TABLE {
        return Err(ConvertError::InvalidContainer("page count > 24"));
    }
    if page_count * 256 > rom.len() {
        return Err(ConvertError::InvalidContainer("pages exceed file size"));
    }
    let mut bank = [0u8; MAX_BANK_TABLE];
    bank.copy_from_slice(&rom[EMBEDDED_BANK_TABLE..EMBEDDED_BANK_TABLE + MAX_BANK_TABLE]);
    Ok(Embedded {
        entry: u16::from_le_bytes([h[0], h[1]]),
        control: h[2],
        multiload: h[5],
        page_count,
        bank,
    })
}

/// makewav's bank-uniformity probe for auto-detected Cuttle Cart images:
/// true only when the first page of every 4K bank is a solid fill of
/// `rom[0]` — the signature of an image that isn't really banked. When it
/// fails, makewav forces the non-SC mode (28/46/F4) over the first-match
/// SC variant. Only consulted for 8K/16K/32K images without an explicit
/// -b, exactly like makewav's `parms.bankSwitchMode < 0` block.
fn banks_uniform(rom: &[u8]) -> bool {
    let v = rom[0];
    rom.as_chunks::<4096>()
        .0
        .iter()
        .all(|bank| bank[..256].iter().all(|&b| b == v))
}

fn layout_for(
    len: usize,
    target: Target,
    bank_mode: Option<BankMode>,
    rom: &[u8],
) -> Result<Layout, ConvertError> {
    if len == 8448 || len == 32767 {
        return Ok(Layout::Embedded(parse_embedded(rom)?));
    }
    // 6144 is a raw 6K image under both targets: control $0D, formula banks
    if len == 6144 {
        return Ok(Layout::Std {
            init_bank: 0,
            pages: 24,
        });
    }
    match target {
        Target::Supercharger => match len {
            2048 => Ok(Layout::Std {
                init_bank: 2,
                pages: 8,
            }),
            4096 => Ok(Layout::Std {
                init_bank: 1,
                pages: 16,
            }),
            _ => Err(ConvertError::UnsupportedSize(len)),
        },
        Target::CuttleCart => {
            let mode = match bank_mode {
                Some(m) if m.file_size == len => m,
                Some(m) => {
                    return Err(ConvertError::BadBankModeSize {
                        mode: m.name,
                        size: len,
                    })
                }
                None => {
                    let mode = BankMode::for_size(len).ok_or(ConvertError::UnsupportedSize(len))?;
                    // makewav's auto-detection: a banked-looking 8K/16K/32K
                    // image gets the non-SC mode instead of the first-match
                    // SC variant. makewav then overlays its CRC table for
                    // known games on top; that part isn't ported.
                    let forced = match len {
                        8192 if !banks_uniform(rom) => Some("28"),
                        16384 if !banks_uniform(rom) => Some("46"),
                        32768 if !banks_uniform(rom) => Some("F4"),
                        _ => None,
                    };
                    match forced {
                        Some(name) => BankMode::by_name(name).unwrap(),
                        None => mode,
                    }
                }
            };
            Ok(Layout::Bank {
                mode,
                pages: len / 256,
            })
        }
    }
}

/// Control byte for raw Supercharger images: 6K → $0D, 2K/4K → $1D, except
/// that a 2K image whose byte $7FD is < $F8 gets $09 — makewav's CommaVid
/// quirk.
fn sc_control(rom: &[u8]) -> u8 {
    match rom.len() {
        6144 => 0x0d,
        2048 if rom[0x7fd] < 0xf8 => 0x09,
        _ => 0x1d,
    }
}

impl Options {
    /// Size-keyed defaults for a Supercharger image (makewav -ts).
    pub fn for_rom(rom: &[u8]) -> Result<Self, ConvertError> {
        Self::resolve(rom, Target::Supercharger, None)
    }

    /// Size-keyed defaults for a Cuttle Cart image (makewav -tc [-b]).
    pub fn for_rom_cc(rom: &[u8], bank_mode: Option<BankMode>) -> Result<Self, ConvertError> {
        Self::resolve(rom, Target::CuttleCart, bank_mode)
    }

    fn resolve(
        rom: &[u8],
        target: Target,
        bank_mode: Option<BankMode>,
    ) -> Result<Self, ConvertError> {
        let layout = layout_for(rom.len(), target, bank_mode, rom)?;
        let (entry, config_byte, multiload) = match &layout {
            Layout::Embedded(e) => (e.entry, e.control, e.multiload),
            Layout::Std { .. } => (
                u16::from_le_bytes([rom[rom.len() - 4], rom[rom.len() - 3]]),
                sc_control(rom),
                0,
            ),
            Layout::Bank { mode, .. } => {
                let v = mode.start_page * 256 + 0xfc;
                (u16::from_le_bytes([rom[v], rom[v + 1]]), mode.control, 0)
            }
        };
        // makewav forces blank pages through under mode MB — keyed off the
        // resolved mode, so auto-detected 64K images behave like -bMB
        let pack = !matches!(
            &layout,
            Layout::Bank { mode, .. } if mode.name == "MB"
        );
        Ok(Options {
            entry,
            config_byte,
            multiload,
            progress_speed: None,
            pack_blank_pages: pack,
            waveform: Waveform::Sine,
            // makewav's fflag default: speed 0 for -ts, 1 for -tc
            speed: match target {
                Target::Supercharger => 0,
                Target::CuttleCart => 1,
            },
            zero_bit_len: None,
            one_bit_len: None,
            volume: None,
            format: Format::Mono44,
            header_seconds: DEFAULT_HEADER_SECONDS,
            clearing_seconds: DEFAULT_CLEARING_SECONDS,
            target,
            bank_mode,
        })
    }
}

/// One load in a tape; `convert_multi` takes a slice of these.
pub struct Load<'a> {
    pub rom: &'a [u8],
    pub options: Options,
}

impl<'a> Load<'a> {
    pub fn new(rom: &'a [u8], options: Options) -> Self {
        Load { rom, options }
    }
}

// ---------------------------------------------------------------- report

pub struct BlockReport {
    /// Index of the page within the ROM file.
    pub file_page: u8,
    /// Bank/page byte as emitted on the tape.
    pub bank_byte: u8,
    pub checksum: u8,
}

pub struct Report {
    pub start_address: u16,
    pub control_byte: u8,
    /// Pages actually emitted (block_count field of the header, u8-wrapped).
    pub block_count: u8,
    /// Pages present in the image.
    pub file_page_count: usize,
    pub multiload: u8,
    pub progress_speed: u16,
    pub blocks: Vec<BlockReport>,
    /// Pages skipped by blank-page packing.
    pub packed_pages: usize,
    /// The page holding the start vector was packed away — the load will
    /// almost certainly crash (included so callers can warn).
    pub entry_page_packed: bool,
    /// 0x55 bytes emitted before this load's 0x54 sync — the leader, or
    /// makewav's separator run plus the leader for chained loads.
    pub leader_bytes: usize,
    /// 0x00 trailer bytes (only meaningful on the last load of a tape).
    pub trailer_bytes: usize,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        writeln!(f, "\tmultiload byte: {:02x}", self.multiload)?;
        writeln!(f, "\tnumber of blocks: {}", self.block_count)?;
        writeln!(f, "\tchecksums: {:02x?}", {
            let v: Vec<u8> = self.blocks.iter().map(|b| b.checksum).collect();
            v
        })?;
        writeln!(
            f,
            "\t{} pages were not included for being empty",
            self.packed_pages
        )?;
        writeln!(f, "\tstart tones: 1")?;
        writeln!(f, "\ttrailer: 1")?;
        if self.entry_page_packed {
            writeln!(f, "\twarning: start-address page was packed away")?;
        }
        Ok(())
    }
}

impl Report {
    /// makewav -d2 style summary lines.
    pub fn summary(&self) -> String {
        format!(
            "  File size         = {size}\n  Start address     = ${hi:02x}{lo:02x}\n  \
             Multi-Load byte   = ${multi:02x}    Page count        = ${cnt:02x}\n  \
             Control-byte      = ${ctrl:02x}    Blank pages       = ${blank:02x}",
            size = self.file_page_count * 256,
            hi = self.start_address >> 8,
            lo = self.start_address & 0xff,
            multi = self.multiload,
            cnt = self.block_count,
            ctrl = self.control_byte,
            blank = self.packed_pages,
        )
    }

    /// makewav -d3 style per-block detail lines.
    pub fn block_details(&self) -> String {
        self.blocks
            .iter()
            .map(|b| {
                format!(
                    " - bank {:2.2}, page {:2.2}, page&bank byte {:2.2x}, checksum {:2.2x}\n",
                    (b.bank_byte & 0x3) + (b.bank_byte & 0xE0) / 8,
                    (b.bank_byte & 0x1c) / 4,
                    b.bank_byte,
                    b.checksum,
                )
            })
            .collect()
    }
}

// ---------------------------------------------------------------- WAV header

pub struct Wav {
    pub chunk_size: u32,
    pub channels: u16,
    pub hz: u32,
    pub byte_rate: u32,
    pub block_align: u16,
    pub depth: u16,
    pub data: Vec<u8>,
}

impl Wav {
    fn new(channels: u16, depth: u16, hz: u32, data: Vec<u8>) -> Wav {
        let bits = (depth as u32) / 8;
        let block_align = channels * bits as u16;
        Wav {
            chunk_size: 36 + data.len() as u32,
            channels,
            hz,
            byte_rate: hz * block_align as u32,
            block_align,
            depth,
            data,
        }
    }
}

fn write_wav(wav: &Wav, mut w: impl Write) -> Result<(), ConvertError> {
    w.write_all(b"RIFF")?;
    w.write_all(&wav.chunk_size.to_le_bytes())?;
    w.write_all(b"WAVEfmt ")?;
    w.write_all(&[0x10, 0, 0, 0])?;
    w.write_all(&[1, 0])?;
    w.write_all(&wav.channels.to_le_bytes())?;
    w.write_all(&wav.hz.to_le_bytes())?;
    w.write_all(&wav.byte_rate.to_le_bytes())?;
    w.write_all(&wav.block_align.to_le_bytes())?;
    w.write_all(&wav.depth.to_le_bytes())?;
    w.write_all(b"data")?;
    w.write_all(&(wav.data.len() as u32).to_le_bytes())?;
    w.write_all(&wav.data)?;
    Ok(())
}

// ---------------------------------------------------------------- waveforms

/// Sample pattern for one encoded bit.
fn bit_pattern(kind: Waveform, len: usize, vol: f64) -> Vec<u8> {
    match kind {
        // makewav createSineWave: first half high, optional 0x80 midpoint
        // for odd lengths, second half low.
        Waveform::Square => {
            let mut v = Vec::with_capacity(len);
            let half = len / 2;
            for _ in 0..half {
                v.push((0xfc as f64 * vol).floor() as u8);
            }
            if len % 2 == 1 {
                v.push(0x80);
            }
            while v.len() < len {
                v.push((0x06 as f64 * vol).floor() as u8);
            }
            v
        }
        Waveform::Sine => tone(len, vol),
    }
}

/// One sine cycle, `cycles` samples — the Go/makewav formula.
fn tone(cycles: usize, volume: f64) -> Vec<u8> {
    (0..cycles)
        .map(|i| {
            ((f64::sin((std::f64::consts::PI * 2.0 * i as f64) / cycles as f64) * volume + 1.0)
                * 128.0)
                .floor() as u8
        })
        .collect()
}

fn volume_factor(v: Option<u8>) -> f64 {
    v.map(|v| (v as f64) / 10.0).unwrap_or(DEFAULT_VOLUME)
}

// ---------------------------------------------------------------- stream

/// Samples per byte under the given bit lengths.
fn byte_len(byte: u8, zero: usize, one: usize) -> usize {
    let pc = byte.count_ones() as usize;
    zero * (8 - pc) + one * pc
}

/// Effective (zero, one) bit lengths: -0/-1 override, else the -f/-k table.
fn bit_lengths(opts: &Options) -> (usize, usize) {
    let t = &BIT_LENGTH[(opts.speed as usize).min(4)][opts.format.khz_idx()];
    (
        opts.zero_bit_len.map_or(t[0], |v| v as usize),
        opts.one_bit_len.map_or(t[1], |v| v as usize),
    )
}

// ---------------------------------------------------------------- cheats

/// One decoded Cheetah code (Bob Colbert's documented 6-hex-digit format).
///
/// Layout: D0D1D2 = low 12 bits of the target address in the $F000-$FFFF
/// cartridge space, D3D4 = byte value to write, D5 = number of *additional*
/// consecutive addresses (so the count is D5+1). Example from the Cheetah
/// docs: 77BEAA writes $EA (NOP) to 11 bytes starting at $F77B.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cheat {
    pub addr: u16,
    pub value: u8,
    pub count: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheatError {
    /// Codes must be exactly six hex digits.
    BadFormat(String),
    /// Cannot patch an empty image.
    EmptyRom,
}

impl fmt::Display for CheatError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            CheatError::BadFormat(s) => {
                write!(f, "{s}: cheat codes are exactly six hex digits")
            }
            CheatError::EmptyRom => write!(f, "cannot apply cheats to an empty image"),
        }
    }
}

impl std::error::Error for CheatError {}

/// Parse one 6-hex-digit Cheetah code.
pub fn parse_cheat(code: &str) -> Result<Cheat, CheatError> {
    let nib = |c: u8| -> Result<u16, CheatError> {
        match c {
            b'0'..=b'9' => Ok((c - b'0') as u16),
            b'a'..=b'f' => Ok((c - b'a' + 10) as u16),
            b'A'..=b'F' => Ok((c - b'A' + 10) as u16),
            _ => Err(CheatError::BadFormat(code.into())),
        }
    };
    let b = code.as_bytes();
    if b.len() != 6 {
        return Err(CheatError::BadFormat(code.into()));
    }
    let d: Vec<u16> = (0..6).map(|i| nib(b[i])).collect::<Result<_, _>>()?;
    Ok(Cheat {
        addr: 0xF000 + (d[0] << 8) + (d[1] << 4) + d[2],
        value: ((d[3] << 4) + d[4]) as u8,
        count: d[5] as u8 + 1,
    })
}

/// Apply cheats to a ROM image in place. Addresses are cartridge-space; the
/// file offset is (addr - $F000) modulo the image size, which reproduces the
/// $F000/$F800 mirroring of 2K images automatically. Returns the decoded
/// cheats applied. Cheetah itself only supported 2K/4K games; here the same
/// modulo rule is applied to any size (for banked 6K images, addresses mean
/// whatever the game's runtime mapping makes of them — file offsets are the
/// only honest interpretation).
pub fn apply_cheats(rom: &mut [u8], codes: &[Cheat]) -> Result<(), CheatError> {
    if rom.is_empty() {
        return Err(CheatError::EmptyRom);
    }
    let len = rom.len();
    for ch in codes {
        for i in 0..ch.count as usize {
            // usize arithmetic: multi-writes may run past $FFFF and wrap
            // around the cartridge space, as they do in hardware
            let a = (ch.addr as usize + i).wrapping_sub(0xF000) % len;
            rom[a] = ch.value;
        }
    }
    Ok(())
}

/// Tape signal characteristics for the effective bit lengths — the widths
/// the Supercharger's input stage actually has to discriminate.
///
/// Assessment criteria are Kevin Horton's (tapedocs.txt / "Mostly Inclusive
/// Atari 2600 Mapper" doc): the loader software adapts to tape speed, but
/// one-bits must be ~90us wider than zero-bits, and ideally 25%+ wider so
/// tracking survives speed fluctuation mid-load. Separately, the analog
/// input filters are tuned for 227us/340us cycles (4405/2941 Hz); higher
/// bit frequencies reach the comparator attenuated — a gradual degradation,
/// not a hard cutoff. The absolute windows in the old docs describe 1982
/// cassette media, and modern digital playback is far cleaner.
#[derive(Clone, Copy, Debug)]
pub struct SignalInfo {
    /// Zero-bit cycle width in microseconds.
    pub zero_us: f64,
    /// One-bit cycle width in microseconds.
    pub one_us: f64,
    /// Zero-bit cycle frequency in Hz.
    pub zero_hz: f64,
    /// One-bit cycle frequency in Hz.
    pub one_hz: f64,
    /// one_us - zero_us: the discriminator's working margin.
    pub diff_us: f64,
    /// one_us / zero_us: margin for tape-speed fluctuation.
    pub ratio: f64,
}

pub fn signal_info(opts: &Options) -> SignalInfo {
    let (z, o) = bit_lengths(opts);
    let us = 1e6 / opts.format.rate() as f64;
    let (zero_us, one_us) = (z as f64 * us, o as f64 * us);
    SignalInfo {
        zero_us,
        one_us,
        zero_hz: 1e6 / zero_us,
        one_hz: 1e6 / one_us,
        diff_us: one_us - zero_us,
        ratio: one_us / zero_us,
    }
}

impl fmt::Display for SignalInfo {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        writeln!(
            f,
            "\tsignal: zero {:.1}us ({:.0}Hz), one {:.1}us ({:.0}Hz)",
            self.zero_us, self.zero_hz, self.one_us, self.one_hz
        )?;
        write!(
            f,
            "\tsignal margin: diff {:.1}us, ratio {:.2}",
            self.diff_us, self.ratio
        )?;
        if self.diff_us < 80.0 {
            write!(
                f,
                " — below the ~90us discriminator floor, likely unreliable"
            )?;
        } else if self.diff_us < 100.0 {
            write!(f, " — at the ~90us discriminator floor, hardware-dependent")?;
        }
        if self.ratio < 1.25 {
            write!(f, "; ratio under 1.25 — no margin for speed drift")?;
        }
        writeln!(f)?;
        if self.zero_hz > 6000.0 {
            writeln!(
                f,
                "\tnote: zero-bit {:.0}Hz is well above the 4405Hz filter tuning; expect attenuation",
                self.zero_hz
            )?;
        }
        Ok(())
    }
}

/// Per-load 0x55 leader byte count — makewav's `hlength - 1` where
/// `hlength = floor(header_seconds * bytes_per_second)` (its loop runs
/// `k = 1..hlength`), at least MIN_LEADER for the sync requirement.
fn leader_bytes(opts: &Options) -> usize {
    let (z, o) = bit_lengths(opts);
    let bps = (opts.format.rate() as usize / (z + o)) / 4;
    let hlength = (opts.header_seconds * bps as f32) as usize;
    hlength.saturating_sub(1).max(MIN_LEADER)
}

/// 0x55 separator bytes between chained loads — makewav's
/// `k < header_seconds * bytes_per_second * 2` loop, i.e. `ceil(B) - 1`
/// bytes for bound `B`.
fn separator_bytes(opts: &Options) -> usize {
    let (z, o) = bit_lengths(opts);
    let bps = (opts.format.rate() as usize / (z + o)) / 4;
    let bound = opts.header_seconds * bps as f32 * 2.0;
    if bound <= 1.0 {
        0
    } else {
        (bound.ceil() as usize).saturating_sub(1)
    }
}

/// 0x00 trailer byte count so the run lasts END_TONE_SECONDS.
fn trailer_bytes(opts: &Options) -> usize {
    let (z, _) = bit_lengths(opts);
    let target = (END_TONE_SECONDS * opts.format.rate() as f32) as usize;
    target.div_ceil(8 * z)
}

/// Bank/page byte for file page `fp` (makewav's generalized formula):
/// (fp%8)*4 + init_bank + (fp%32)/8 + (fp/32)*32 — the last two terms only
/// matter for >24-page Cuttle Cart images.
fn bank_byte(fp: usize, init_bank: u8) -> u8 {
    ((fp % 8) * 4 + (fp % 32) / 8 + (fp / 32) * 32) as u8 + init_bank
}

/// Per-load byte stream: leader + sync + header + page packets + trailer.
/// `leader` is the 0x55 run emitted before the 0x54 sync — the load's own
/// leader for the first load, separator + leader for chained loads.
fn build_load_stream(
    rom: &[u8],
    opts: &Options,
    leader: usize,
    with_trailer: bool,
) -> Result<(Vec<u8>, Report), ConvertError> {
    for (field, v) in [
        ("header", opts.header_seconds),
        ("clearing", opts.clearing_seconds),
    ] {
        if !(v.is_finite() && v > 0.0 && v <= 10.0) {
            return Err(ConvertError::BadSeconds(field, v));
        }
    }
    for v in [opts.zero_bit_len, opts.one_bit_len].into_iter().flatten() {
        if !(1..=MAX_BIT_LEN).contains(&v) {
            return Err(ConvertError::BadBitLength(v));
        }
    }
    if let Some(v) = opts.volume {
        if !(1..=10).contains(&v) {
            return Err(ConvertError::BadVolume(v));
        }
    }
    // degenerate lengths: a sine cycle needs 3+ samples to leave the mean
    // at all (len 1-2 sample only the zero crossings); a square needs 2+
    // (len 1 emits just the midpoint). makewav accepts these and emits a
    // silent tape; silence is never the intent, so we refuse instead.
    let min_len = match opts.waveform {
        Waveform::Sine => 3,
        Waveform::Square => 2,
    };
    for v in [opts.zero_bit_len, opts.one_bit_len].into_iter().flatten() {
        if v < min_len {
            return Err(ConvertError::SilentBitLength(v));
        }
    }
    // the table-driven lengths are all >= 3, so only overrides can trip this
    let layout = layout_for(rom.len(), opts.target, opts.bank_mode, rom)?;
    let (pages, bank_of, entry_page) = match &layout {
        Layout::Std { init_bank, pages } => (*pages, *init_bank, Some(*pages - 1)),
        Layout::Embedded(e) => (e.page_count, 0, None),
        Layout::Bank { mode, pages } => (*pages, 0, Some(mode.start_page)),
    };

    let pack = opts.pack_blank_pages;
    let mut stream = Vec::with_capacity(leader + 9 + pages * 258);
    let mut report = Report {
        start_address: opts.entry,
        control_byte: opts.config_byte,
        block_count: 0,
        file_page_count: pages,
        multiload: opts.multiload,
        progress_speed: 0,
        blocks: Vec::new(),
        packed_pages: 0,
        entry_page_packed: false,
        leader_bytes: leader,
        trailer_bytes: if with_trailer { trailer_bytes(opts) } else { 0 },
    };

    stream.resize(leader, 0x55);
    stream.push(0x54);

    // header: written after the page loop in makewav, but fields don't
    // depend on emission order — checksum needs block_count first, so
    // collect blocks then emit header.
    let mut blocks = Vec::new();
    let mut nonblank_pages = 0usize;
    for fp in 0..pages {
        let page = &rom[fp * 256..fp * 256 + 256];
        let blank = page.windows(2).all(|w| w[0] == w[1]);
        if !blank {
            nonblank_pages += 1;
        }
        if blank && pack {
            report.packed_pages += 1;
            if entry_page == Some(fp) {
                report.entry_page_packed = true;
            }
            continue;
        }
        let bank = match &layout {
            Layout::Embedded(e) => e.bank[fp],
            _ => bank_byte(fp, bank_of),
        };
        let sum: u8 = page.iter().fold(0, |a: u8, b| a.wrapping_add(*b));
        let checksum = 0x55u8.wrapping_sub(bank).wrapping_sub(sum);
        report.blocks.push(BlockReport {
            file_page: fp as u8,
            bank_byte: bank,
            checksum,
        });
        blocks.push((bank, checksum, page));
    }

    let emitted = report.blocks.len();
    report.block_count = emitted as u8;
    // makewav computes the speed bytes from the non-blank page count before
    // applying the -p override, so a pack-disabled tape with blank pages
    // still gets speed bytes reflecting the packed size; replicated for
    // byte parity even though the emitted-block count would be more coherent
    let speed = opts.progress_speed.unwrap_or_else(|| {
        let hi = (nonblank_pages / 21 + 1) as u16;
        let lo = (nonblank_pages * 256 / 21) as u16 - (hi - 1) * 256;
        (hi << 8) | lo
    });
    report.progress_speed = speed;

    let [elo, ehi] = opts.entry.to_le_bytes();
    let [slo, shi] = speed.to_le_bytes();
    stream.push(elo);
    stream.push(ehi);
    stream.push(opts.config_byte);
    stream.push(report.block_count);
    stream.push(
        0x55u8
            .wrapping_sub(elo)
            .wrapping_sub(ehi)
            .wrapping_sub(opts.config_byte)
            .wrapping_sub(report.block_count)
            .wrapping_sub(opts.multiload)
            .wrapping_sub(slo)
            .wrapping_sub(shi),
    );
    stream.push(opts.multiload);
    stream.push(slo);
    stream.push(shi);

    for (bank, checksum, page) in blocks {
        stream.push(bank);
        stream.push(checksum);
        stream.extend_from_slice(page);
    }

    if with_trailer {
        stream.resize(stream.len() + trailer_bytes(opts), 0x00);
    }
    Ok((stream, report))
}

/// Whole-tape byte stream for one or more loads: the first load gets its
/// own leader, chained loads get makewav's separator run plus their own
/// leader. The 0x00 trailer runs once, at the end.
fn build_stream(loads: &[Load]) -> Result<(Vec<u8>, Vec<Report>), ConvertError> {
    let mut stream = Vec::new();
    let mut reports = Vec::with_capacity(loads.len());
    for (i, load) in loads.iter().enumerate() {
        let leader = if i == 0 {
            leader_bytes(&load.options)
        } else {
            // saturating: absurd header_seconds values are rejected inside
            // build_load_stream before the count is ever used
            separator_bytes(&load.options).saturating_add(leader_bytes(&load.options))
        };
        let (s, r) = build_load_stream(load.rom, &load.options, leader, i == loads.len() - 1)?;
        stream.extend_from_slice(&s);
        reports.push(r);
    }
    Ok((stream, reports))
}

// ---------------------------------------------------------------- encode

/// Turn the tape byte stream into PCM samples for `opts`' format:
/// clearing tone (first load only), then per-byte bit patterns. The 0x00
/// trailer is part of `stream` already.
fn encode(stream: &[u8], opts: &Options, with_clearing: bool) -> Vec<u8> {
    let (zlen, olen) = bit_lengths(opts);
    let vol = volume_factor(opts.volume);
    let rate = opts.format.rate() as usize;

    // per-byte pattern table: each tape byte → its sample sequence
    let table: Vec<Vec<u8>> = (0..256u16)
        .map(|b| {
            let mut v = Vec::with_capacity(byte_len(b as u8, zlen, olen));
            for bit in 0..8 {
                let pat = bit_pattern(
                    opts.waveform,
                    if (b << bit) as u8 > 127 { olen } else { zlen },
                    vol,
                );
                v.extend_from_slice(&pat);
            }
            v
        })
        .collect();

    // -k2: each 8-bit mono sample becomes a 16-bit stereo frame:
    // little-endian signed value = (s - 128) << 8 == bytes [0, s+0x80].
    // Expansion happens once on the 256 cache-hot table entries (and the
    // clearing tone) rather than per emitted sample, so the main loop below
    // is a large memcpy per tape byte in every format.
    let stereo_frames = |mono: &[u8]| -> Vec<u8> {
        let mut out = vec![0u8; mono.len() * 4];
        for (frame, &s) in out.as_chunks_mut::<4>().0.iter_mut().zip(mono) {
            let hi = s.wrapping_add(0x80);
            frame[1] = hi;
            frame[3] = hi;
        }
        out
    };
    let mut table = table;
    if opts.format == Format::Stereo44 {
        for entry in table.iter_mut() {
            *entry = stereo_frames(entry);
        }
    }

    let clen = CLEARING_LEN[opts.format.khz_idx()];
    let mut clearing = tone(clen, vol);
    if opts.format == Format::Stereo44 {
        clearing = stereo_frames(&clearing);
    }
    let clearing_reps = if with_clearing {
        (opts.clearing_seconds * rate as f32 / clen as f32) as usize
    } else {
        0
    };

    let sample_scale = if opts.format == Format::Stereo44 {
        4
    } else {
        1
    };
    let mut data: Vec<u8> = Vec::with_capacity(
        clearing.len() * clearing_reps + stream.len() * 8 * zlen.max(olen) * sample_scale,
    );
    for _ in 0..clearing_reps {
        data.extend_from_slice(&clearing);
    }
    for &b in stream {
        data.extend_from_slice(&table[b as usize]);
    }
    data
}

// ---------------------------------------------------------------- public API

/// Convert a single load to a .wav stream. Same as `convert_multi` with one
/// load; kept as the simple entry point.
pub fn convert(rom: &[u8], opts: &Options, w: impl Write) -> Result<Report, ConvertError> {
    let mut reports = convert_multi(&[Load::new(rom, opts.clone())], w)?;
    Ok(reports.remove(0))
}

/// Convert one or more loads into a single tape .wav: clearing tone once,
/// then each load's leader/header/pages, separated by a 2x+1x 0x55 leader,
/// with a 0x00 trailer at the end.
pub fn convert_multi(loads: &[Load], w: impl Write) -> Result<Vec<Report>, ConvertError> {
    if loads.is_empty() {
        return Err(ConvertError::EmptyTape);
    }
    let (stream, reports) = build_stream(loads)?;
    let data = encode(&stream, &loads[0].options, true);
    let wav = match loads[0].options.format {
        Format::Mono22 => Wav::new(1, 8, 22050, data),
        Format::Mono44 => Wav::new(1, 8, 44100, data),
        Format::Stereo44 => Wav::new(2, 16, 44100, data),
    };
    write_wav(&wav, w)?;
    Ok(reports)
}

/// The tape byte stream without audio encoding (makewav -r): leader, sync,
/// header, page packets, separators, trailer — exactly what `convert` puts
/// on the tape, byte for byte.
pub fn convert_raw(rom: &[u8], opts: &Options, w: impl Write) -> Result<Report, ConvertError> {
    let mut reports = convert_raw_multi(&[Load::new(rom, opts.clone())], w)?;
    Ok(reports.remove(0))
}

/// Raw byte stream for a chained tape.
pub fn convert_raw_multi(loads: &[Load], mut w: impl Write) -> Result<Vec<Report>, ConvertError> {
    if loads.is_empty() {
        return Err(ConvertError::EmptyTape);
    }
    let (stream, reports) = build_stream(loads)?;
    w.write_all(&stream)?;
    Ok(reports)
}
