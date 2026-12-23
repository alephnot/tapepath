use std::time::Instant;

fn main() {
    let rom: Vec<u8> = (0..65536u32).map(|i| (i * 37) as u8).collect();
    let mb = tapepath::BANK_MODES
        .iter()
        .find(|m| m.name == "MB")
        .copied();
    let mut opts = tapepath::Options::for_rom_cc(&rom, mb).unwrap();

    // mono baseline
    for fmt in [tapepath::Format::Mono44, tapepath::Format::Stereo44] {
        opts.format = fmt;
        // warmup
        let mut w = Vec::new();
        tapepath::convert(&rom, &opts, &mut w).unwrap();
        let t = Instant::now();
        let mut total_bytes = 0usize;
        for _ in 0..10 {
            let mut w = Vec::new();
            tapepath::convert(&rom, &opts, &mut w).unwrap();
            total_bytes = w.len();
        }
        let dt = t.elapsed().as_secs_f64() / 10.0;
        println!(
            "{:?}: {:.2}ms for {:.1}MB ({:.0} MB/s)",
            fmt,
            dt * 1000.0,
            total_bytes as f64 / 1e6,
            total_bytes as f64 / 1e6 / dt
        );
    }
}
