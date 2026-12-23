//! CLI integration tests: run the built binary and check exit codes,
//! stdout report text, flag overrides, chaining and output formats.

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tapepath")
}

fn tmpdir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("supercharge-cli-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_rom(dir: &Path, name: &str, size: usize) -> PathBuf {
    let rom: Vec<u8> = (0..size)
        .map(|i| (i as u8).wrapping_mul(37) ^ (i >> 8) as u8)
        .collect();
    let p = dir.join(name);
    std::fs::write(&p, &rom).unwrap();
    p
}

fn run(args: &[&str]) -> std::process::Output {
    Command::new(bin()).args(args).output().unwrap()
}

#[test]
fn usage_when_no_args() {
    let out = run(&[]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("Usage:"));
}

#[test]
fn converts_4k_by_default() {
    let dir = tmpdir();
    let rom = write_rom(&dir, "game.bin", 4096);
    let out = run(&[rom.to_str().unwrap()]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("game.bin converted"), "{}", stdout);
    assert!(stdout.contains("\tnumber of blocks: 16"), "{}", stdout);
    assert!(dir.join("game.wav").exists());
}

#[test]
fn refuses_overwrite_without_o() {
    let dir = tmpdir();
    let rom = write_rom(&dir, "twice.bin", 2048);
    std::fs::write(dir.join("twice.wav"), b"x").unwrap();
    let out = run(&[rom.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("already exists"));
    // -o allows it
    let out = run(&["-o", rom.to_str().unwrap()]);
    assert!(out.status.success());
}

#[test]
fn output_name_flag() {
    let dir = tmpdir();
    let rom = write_rom(&dir, "src.bin", 2048);
    let out_name = dir.join("custom.wav");
    let out = run(&["-O", out_name.to_str().unwrap(), rom.to_str().unwrap()]);
    assert!(out.status.success());
    assert!(out_name.exists());
    // glued form too
    let out2 = dir.join("glued.wav");
    let out = run(&[
        &format!("-O{}", out2.to_str().unwrap()),
        "-o",
        rom.to_str().unwrap(),
    ]);
    assert!(out.status.success());
    assert!(out2.exists());
}

#[test]
fn rejects_bad_rom_and_bad_flag() {
    let dir = tmpdir();
    let rom = write_rom(&dir, "bad.bin", 1000);
    let out = run(&[rom.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported ROM size"));

    let out = run(&["-z"]);
    assert_eq!(out.status.code(), Some(2));
    let out = run(&["-c", "zz", "x.bin"]);
    assert_eq!(out.status.code(), Some(2));
    let out = run(&["-v", "11", "x.bin"]);
    assert_eq!(out.status.code(), Some(2));
    let out = run(&["-b", "NOPE", "x.bin"]);
    assert_eq!(out.status.code(), Some(2));
    // degenerate flag args must error cleanly, not panic
    for arg in ["---", "-\u{e9}", "-c"] {
        let out = run(&[arg]);
        assert_eq!(out.status.code(), Some(2), "arg {:?}", arg);
    }
    // "-" is a positional (a rom file named "-"), not a flag
    let out = run(&["-"]);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn raw_mode_writes_byte_stream() {
    let dir = tmpdir();
    let rom = write_rom(&dir, "raw.bin", 2048);
    let out = run(&["-r", rom.to_str().unwrap()]);
    assert!(out.status.success());
    let raw = std::fs::read(dir.join("raw.raw")).unwrap();
    let leader_end = raw.iter().position(|&b| b != 0x55).unwrap();
    assert!(leader_end >= 256);
    assert_eq!(raw[leader_end], 0x54);
    assert_eq!(raw[leader_end + 4], 8, "block count field");
    let trailer_start = leader_end + 9 + 8 * 258;
    assert!(raw.len() > trailer_start, "trailer missing");
    assert!(raw[trailer_start..].iter().all(|&b| b == 0));
}

#[test]
fn packing_off_flag() {
    let dir = tmpdir();
    let mut rom: Vec<u8> = (0..4096)
        .map(|i| (i as u8).wrapping_mul(37) ^ (i >> 8) as u8)
        .collect();
    for i in 0..256 {
        rom[3 * 256 + i] = 0x00;
    }
    let p = dir.join("pack.bin");
    std::fs::write(&p, &rom).unwrap();

    let out = run(&[p.to_str().unwrap()]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\tnumber of blocks: 15"), "{}", stdout);
    assert!(stdout.contains("1 pages were not included"), "{}", stdout);

    let out = run(&["-p", "-o", p.to_str().unwrap()]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\tnumber of blocks: 16"), "{}", stdout);
}

#[test]
fn encoder_flags_end_to_end() {
    let dir = tmpdir();
    let rom = write_rom(&dir, "enc.bin", 4096);
    let out = run(&[
        "-f4",
        "-w0",
        "-k2",
        "-v5",
        "-H2.0",
        "-i0.2",
        "-d3",
        rom.to_str().unwrap(),
    ]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    // detail level 3 prints the summary and per-block lines
    assert!(stdout.contains("Start address"), "{}", stdout);
    assert!(stdout.contains("page&bank byte"), "{}", stdout);

    // -k2 means a 16-bit stereo WAV header
    let wav = std::fs::read(dir.join("enc.wav")).unwrap();
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 2, "channels");
    assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16, "depth");
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 44100);

    // -k0 means 22kHz mono
    let out = run(&["-k0", "-o", rom.to_str().unwrap()]);
    assert!(out.status.success());
    let wav = std::fs::read(dir.join("enc.wav")).unwrap();
    assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1, "channels");
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 22050);
}

#[test]
fn cuttle_cart_mode() {
    let dir = tmpdir();
    let rom = write_rom(&dir, "cc8k.bin", 8192);
    // 8K is rejected for the Supercharger target
    let out = run(&[rom.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    // but converts under -tc with the default (first-matching) mode
    let out = run(&["-tc", rom.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout_blocks(&out, 32));
    // and with an explicit -b mode
    let out = run(&["-tc", "-b", "F8", "-o", rom.to_str().unwrap()]);
    assert!(out.status.success());
    // mismatch: -b F4 is a 32K mode
    let out = run(&["-tc", "-b", "F4", rom.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
}

fn stdout_blocks(out: &std::process::Output, n: usize) -> bool {
    String::from_utf8_lossy(&out.stdout).contains(&format!("\tnumber of blocks: {}", n))
}

#[test]
fn chained_loads() {
    let dir = tmpdir();
    let a = write_rom(&dir, "part1.bin", 4096);
    let b = write_rom(&dir, "part2.bin", 2048);
    let chained = format!("{}+{}", a.display(), b.display());
    let out = run(&[&chained]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    // both parts reported, output named after the first
    assert!(stdout.contains("part1.bin converted"), "{}", stdout);
    assert!(stdout.contains("part2.bin converted"), "{}", stdout);
    assert!(dir.join("part1.wav").exists());
    // multiload bytes count up from 0
    assert!(stdout.contains("\tmultiload byte: 00"), "{}", stdout);
    assert!(stdout.contains("\tmultiload byte: 01"), "{}", stdout);
    // raw stream of the chain holds two sync bytes
    let out = run(&["-r", "-o", &chained]);
    assert!(out.status.success());
    let raw = std::fs::read(dir.join("part1.raw")).unwrap();
    // a sync byte is a 0x54 preceded by at least 256 leader 0x55s
    let syncs = (256..raw.len())
        .filter(|&i| raw[i] == 0x54 && raw[i - 256..i].iter().all(|&b| b == 0x55))
        .count();
    assert_eq!(syncs, 2, "two loads on the tape");
}

#[test]
fn accepts_8448_container() {
    let dir = tmpdir();
    // an all-zero container: page count byte is 0 -> no blocks, but valid
    let p = dir.join("stella.bin");
    std::fs::write(&p, vec![0u8; 8448]).unwrap();
    let out = run(&[p.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(dir.join("stella.wav").exists());
}

#[test]
fn overrides_and_quirk() {
    let dir = tmpdir();
    let rom = write_rom(&dir, "ovr.bin", 4096);
    let out = run(&["-c", "09", "-s", "d123", "-m07", rom.to_str().unwrap()]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\tmultiload byte: 07"), "{}", stdout);
    let stdout2 = {
        let out = run(&[
            "-c",
            "09",
            "-s",
            "d123",
            "-m07",
            "-d2",
            "-o",
            rom.to_str().unwrap(),
        ]);
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    assert!(stdout2.contains("Start address     = $d123"), "{}", stdout2);
    assert!(stdout2.contains("Control-byte      = $09"), "{}", stdout2);

    // detail level 0 is quiet
    let out = run(&["-d0", "-o", rom.to_str().unwrap()]);
    assert!(out.status.success());
    assert!(out.stdout.is_empty(), "quiet at -d0");
}

#[test]
fn cheat_flag_end_to_end() {
    let dir = tmpdir();
    let rom = write_rom(&dir, "cheatme.bin", 4096);
    // write_rom fills byte i with (i*37)^(i>>8): at offset 0x100 that is
    // 0x37^0x01 = 0x36; cheat 100FF0 writes $FF there
    let out = run(&["-o", "-x", "100FF0", rom.to_str().unwrap()]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("\tcheat: 1 byte of $ff at $f100"),
        "{}",
        stdout
    );
    // verify the patched byte really is in the raw stream
    let out = run(&[
        "-o",
        "-r",
        "-x",
        "100FF0",
        "-O",
        dir.join("cheatme.raw").to_str().unwrap(),
        rom.to_str().unwrap(),
    ]);
    assert!(out.status.success());
    let raw = std::fs::read(dir.join("cheatme.raw")).unwrap();
    // the byte at file offset 0x100 travels inside the page-1 packet;
    // simplest robust check: an isolated $FF exists that was not in the
    // unpatched stream. compare against a conversion without the cheat
    let out = run(&[
        "-o",
        "-r",
        "-O",
        dir.join("plain.raw").to_str().unwrap(),
        rom.to_str().unwrap(),
    ]);
    assert!(out.status.success());
    let plain = std::fs::read(dir.join("plain.raw")).unwrap();
    let ff = |v: &[u8]| v.iter().filter(|&&b| b == 0xFF).count();
    assert!(ff(&raw) > ff(&plain), "cheat byte missing from stream");
}

#[test]
fn cheat_flag_multiple_and_comma() {
    let dir = tmpdir();
    let rom = write_rom(&dir, "multi.bin", 4096);
    let out = run(&[
        "-o",
        "-x",
        "100FF0,200AA1",
        "-x",
        "77BEAA",
        rom.to_str().unwrap(),
    ]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("at $f100"), "{}", stdout);
    assert!(stdout.contains("at $f200"), "{}", stdout);
    assert!(stdout.contains("at $f77b"), "{}", stdout);
    assert!(stdout.contains("11 bytes of $ea"), "{}", stdout);
}

#[test]
fn cheat_flag_rejects_bad_code() {
    let dir = tmpdir();
    let rom = write_rom(&dir, "bad.bin", 4096);
    let out = run(&["-x", "XYZ123", rom.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("six hex digits"));
}
