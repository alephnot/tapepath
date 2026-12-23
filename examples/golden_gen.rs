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

fn main() {
    let rom4k = patterned(4096, 37, 8);
    let rom4kb = patterned(4096, 53, 6);
    let rom2k = patterned(2048, 37, 8);
    let rom6k = patterned(6144, 37, 8);
    let rom8k = patterned(8192, 37, 8);

    let cases: Vec<(&str, Vec<u8>, Options)> = vec![
        (
            "std4k_sine",
            rom4k.clone(),
            Options::for_rom(&rom4k).unwrap(),
        ),
        ("std4k_square", rom4k.clone(), {
            let mut o = Options::for_rom(&rom4k).unwrap();
            o.waveform = Waveform::Square;
            o
        }),
        ("std4k_f1", rom4k.clone(), {
            let mut o = Options::for_rom(&rom4k).unwrap();
            o.speed = 1;
            o
        }),
        ("std4k_22k", rom4k.clone(), {
            let mut o = Options::for_rom(&rom4k).unwrap();
            o.format = Format::Mono22;
            o
        }),
        ("std4k_stereo", rom4k.clone(), {
            let mut o = Options::for_rom(&rom4k).unwrap();
            o.format = Format::Stereo44;
            o
        }),
        ("std2k", rom2k.clone(), Options::for_rom(&rom2k).unwrap()),
        ("std6k", rom6k.clone(), Options::for_rom(&rom6k).unwrap()),
        (
            "cc_f8sc",
            rom8k.clone(),
            Options::for_rom_cc(&rom8k, BankMode::by_name("F8SC")).unwrap(),
        ),
    ];

    for (name, rom, opts) in &cases {
        let mut raw = Vec::new();
        convert_raw(rom, opts, &mut raw).unwrap();
        let mut wav = Vec::new();
        convert(rom, opts, &mut wav).unwrap();
        println!(
            "{}: raw_len={} raw_fnv={:016x} wav_len={} wav_fnv={:016x}",
            name,
            raw.len(),
            fnv(&raw),
            wav.len(),
            fnv(&wav)
        );
    }

    // chained multiload
    let opts = Options::for_rom(&rom4k).unwrap();
    let opts2 = {
        let mut o = opts.clone();
        o.multiload = 1;
        o
    };
    let loads = [
        Load::new(&rom4k[..], opts.clone()),
        Load::new(&rom4kb[..], opts2),
    ];
    let mut raw = Vec::new();
    convert_raw_multi(&loads, &mut raw).unwrap();
    let mut wav = Vec::new();
    convert_multi(&loads, &mut wav).unwrap();
    println!(
        "chain: raw_len={} raw_fnv={:016x} wav_len={} wav_fnv={:016x}",
        raw.len(),
        fnv(&raw),
        wav.len(),
        fnv(&wav)
    );
}
