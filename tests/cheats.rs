//! Cheetah-format cheat codes: parsing, application, pipeline ordering.

use tapepath::{apply_cheats, convert_raw, parse_cheat, CheatError, Options};

fn rom4k() -> Vec<u8> {
    let mut r = vec![0u8; 4096];
    for (i, b) in r.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    // entry vector at the end so conversion is well-formed
    r[4092] = 0x00;
    r[4093] = 0xF0;
    r
}

#[test]
fn parses_documented_example() {
    // the cheetah docs' own example: 77BEAA = 11 NOPs at $F77B
    let ch = parse_cheat("77BEAA").unwrap();
    assert_eq!(ch.addr, 0xF77B);
    assert_eq!(ch.value, 0xEA);
    assert_eq!(ch.count, 11);
    // case-insensitive
    assert_eq!(parse_cheat("77beaa").unwrap(), ch);
    // count digit is count-1: xxxxxx0 means a single write
    assert_eq!(parse_cheat("714080").unwrap().count, 1);
}

#[test]
fn rejects_bad_codes() {
    assert_eq!(
        parse_cheat("77BEA"),
        Err(CheatError::BadFormat("77BEA".into()))
    );
    assert_eq!(
        parse_cheat("77BEAA0"),
        Err(CheatError::BadFormat("77BEAA0".into()))
    );
    assert_eq!(
        parse_cheat("77BEXA"),
        Err(CheatError::BadFormat("77BEXA".into()))
    );
}

#[test]
fn applies_at_cartridge_address() {
    let mut r = rom4k();
    let ch = parse_cheat("77BEAA").unwrap();
    apply_cheats(&mut r, &[ch]).unwrap();
    let base = 0xF77B - 0xF000;
    for i in 0..11 {
        assert_eq!(r[base + i], 0xEA, "offset {i} not patched");
    }
    // surrounding bytes untouched
    assert_ne!(r[base - 1], 0xEA);
    assert_ne!(r[base + 11], 0xEA);
}

#[test]
fn mirrors_2k_address_space() {
    let mut r = vec![0u8; 2048];
    r[2044] = 0x00;
    r[2045] = 0xF8;
    // $FF7B and $F77B are the same byte in a mirrored 2K image
    let ch = parse_cheat("F7BAA0").unwrap();
    apply_cheats(&mut r, &[ch]).unwrap();
    // $FF7B lands at file offset $77B — proof the mirroring works is that
    // a high-half address wrote a low-half byte at all
    assert_eq!(r[0x77B], 0xAA);
}

#[test]
fn cheats_apply_before_packing() {
    // a fully-blank page that a cheat writes to must no longer be packed away
    let mut r = vec![0u8; 4096];
    r[4092] = 0x00;
    r[4093] = 0xF0;
    // without the cheat, page 3 ($F300-$F3FF, all zeros) is packed
    // write one byte into it via cheat: $F300 = page 3 start... use 30xAA0-ish
    let ch = parse_cheat("300AA0").unwrap();
    assert_eq!(ch.addr, 0xF300);
    apply_cheats(&mut r, &[ch]).unwrap();
    assert_eq!(r[0x300], 0xAA);

    let opts = Options::for_rom(&r).unwrap();
    let mut out = Vec::new();
    let report = tapepath::convert(&r, &opts, &mut out).unwrap();
    // all 16 pages must now be emitted despite 15 of them being blank-ish
    // (page holding the entry vector plus patched page are nonblank anyway;
    // the key check: block 3 exists in the stream)
    let emitted: Vec<u8> = report.blocks.iter().map(|b| b.file_page).collect();
    assert!(emitted.contains(&3), "patched page was packed: {emitted:?}");
}

#[test]
fn patched_bytes_reach_the_tape_stream() {
    let mut r = rom4k();
    let ch = parse_cheat("77BEAA").unwrap();
    apply_cheats(&mut r, &[ch]).unwrap();
    let opts = Options::for_rom(&r).unwrap();
    let mut raw = Vec::new();
    convert_raw(&r, &opts, &mut raw).unwrap();
    // the byte at file offset 0x77B lives in the page-7 packet; simplest
    // end-to-end assertion: the count of 0xEA bytes in the whole stream
    // matches what patching put there (entry-vector bytes are not 0xEA)
    let expected = r.iter().filter(|&&b| b == 0xEA).count();
    let intape = raw.iter().filter(|&&b| b == 0xEA).count();
    assert!(intape >= expected);
}

#[test]
fn multi_write_wrapping_past_top_of_memory() {
    // regression: writes crossing $FFFF panicked with subtraction overflow
    let mut r = rom4k();
    let ch = parse_cheat("FFFA05").unwrap(); // $FFFF + 6 writes wraps past the top
    assert_eq!(ch.addr, 0xFFFF);
    assert_eq!(ch.count, 6);
    apply_cheats(&mut r, &[ch]).unwrap();
    // write 0 hits the last byte of the image; writes 1-5 wrap through
    // $0000 in cartridge space and land at the image start
    assert_eq!(r[4095], 0xA0);
    for (i, b) in r.iter().take(5).enumerate() {
        assert_eq!(*b, 0xA0, "wrapped write {i} missing");
    }
}
