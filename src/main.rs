use std::path::{Path, PathBuf};
use std::process::ExitCode;

use tapepath::{
    apply_cheats, convert_multi, convert_raw_multi, parse_cheat, signal_info, BankMode, Cheat,
    Format, Load, Options, Target, Waveform,
};

fn usage(prog: &str) {
    println!(
        "Usage: {} [flags] singleLd.bin [multiLd1[+multiLd2...+multiLdn]]",
        prog
    );
    println!();
    println!("  -o     overwrite existing output files");
    println!("  -ONAME write output to NAME (default: <rom>.wav or <rom>.raw)");
    println!("  -r     create raw tape byte stream instead of a .wav file");
    println!("  -p     force \"blank pages\" to be transferred (packing off)");
    println!("  -ts    target the Supercharger (default)");
    println!("  -tc    target the Cuttle Cart (bankswitched ROMs to 64K)");
    println!("  -bMODE bankswitch mode for -tc: 2K CV 4K 28SC F8SC 28 F8 FE 3F E0 FA 2A 3A");
    println!("         FANR 2ANR 3ANR 46SC F6SC 26SC 36SC 46 F6 26 36 E7 E7NR F4SC 24SC");
    println!("         34SC 44SC F4 24 34 44 MB");
    println!("  -cXX   control byte, hex (overrides size/mode default)");
    println!("  -sXXXX start address, hex (default: reset vector)");
    println!("  -mXX   multiload byte, hex (chained loads count up from it)");
    println!("  -f#    speed of load, 0-4 (default 0 for -ts, 1 for -tc)");
    println!("  -0#    zero bit length in samples, 1-80 (overrides -f)");
    println!("  -1#    one bit length in samples, 1-80 (overrides -f)");
    println!("  -w#    waveform: 0 for square, 1 for sine (default 1)");
    println!("  -k#    format: 0=22kHz, 1=44kHz (default), 2=44kHz 16-bit stereo");
    println!("  -v#    volume level 1-10 (default ~9.8)");
    println!("  -H#    header tone length in seconds (default 1.0)");
    println!("  -i#    clearing tone length in seconds (default 0.1)");
    println!("  -d#    detail level 0-3 (default 1)");
    println!("  -x#    apply cheetah cheat code(s), comma-separated (repeatable)");
    println!();
    println!("Values may be glued (-c1d), separate (-c 1d) or joined (-c=1d).");
    println!("Supercharger ROMs: 2048, 4096, 6144, 8448 or 32767 bytes. Converted");
    println!("WAV files are saved in the same directory as the ROM file.");
}

struct Cli {
    overwrite: bool,
    outfile: Option<String>,
    raw: bool,
    pack_off: bool,
    control: Option<u8>,
    start: Option<u16>,
    multiload: Option<u8>,
    target: Target,
    bank_mode: Option<BankMode>,
    speed: Option<u8>,
    zero_len: Option<u8>,
    one_len: Option<u8>,
    waveform: Waveform,
    format: Format,
    volume: Option<u8>,
    header_seconds: f32,
    clearing_seconds: f32,
    detail: u8,
    cheats: Vec<Cheat>,
}

impl Default for Cli {
    fn default() -> Self {
        Cli {
            overwrite: false,
            outfile: None,
            raw: false,
            pack_off: false,
            control: None,
            start: None,
            multiload: None,
            target: Target::Supercharger,
            bank_mode: None,
            speed: None,
            zero_len: None,
            one_len: None,
            waveform: Waveform::Sine,
            format: Format::Mono44,
            volume: None,
            header_seconds: 1.0,
            clearing_seconds: 0.1,
            detail: 1,
            cheats: Vec::new(),
        }
    }
}

/// Flags that take a value (glued, `=` or next-arg forms).
const VALUE_FLAGS: &[char] = &[
    'c', 's', 'm', 'b', 't', 'f', '0', '1', 'w', 'k', 'v', 'H', 'i', 'd', 'O', 'x',
];

fn main() -> ExitCode {
    let mut args = std::env::args();
    let prog = Path::new(&args.next().unwrap_or_else(|| "tapepath".into()))
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "tapepath".into());

    // Parse command line arguments, following Go's flag package semantics:
    // flag parsing stops at the first non-flag argument or "--". Value flags
    // accept "-c xx", "-c=xx" and the glued makewav form "-cxx".
    let mut cli = Cli::default();
    let mut files = Vec::new();
    macro_rules! die {
        ($($a:tt)*) => {{
            eprintln!($($a)*);
            return ExitCode::from(2);
        }};
    }
    while let Some(a) = args.next() {
        if a == "--" {
            files.extend(args);
            break;
        }
        if !a.starts_with('-') || a == "-" {
            files.push(a);
            files.extend(args);
            break;
        }
        let body = a.trim_start_matches('-');
        match body {
            "o" | "o=true" => cli.overwrite = true,
            "o=false" => cli.overwrite = false,
            "p" => cli.pack_off = true,
            "r" => cli.raw = true,
            "h" | "help" => {
                usage(&prog);
                return ExitCode::SUCCESS;
            }
            "d" => cli.detail = 3,
            _ => {
                let mut chars = body.chars();
                let Some(name) = chars.next() else {
                    die!("flag provided but not defined: {}", a);
                };
                if !VALUE_FLAGS.contains(&name) {
                    die!("flag provided but not defined: -{}", name);
                }
                let rest = chars.as_str();
                let val = if rest.is_empty() {
                    match args.next() {
                        Some(v) => v,
                        None => die!("flag needs an argument: -{}", name),
                    }
                } else {
                    rest.strip_prefix('=').unwrap_or(rest).to_string()
                };
                let hex = val.strip_prefix("0x").unwrap_or(&val);
                macro_rules! num {
                    ($ty:ty, 10) => {
                        match hex.parse::<$ty>() {
                            Ok(v) => v,
                            Err(_) => die!("illegal value for -{}: {}", name, val),
                        }
                    };
                    ($ty:ty, $radix:expr) => {
                        match <$ty>::from_str_radix(hex, $radix) {
                            Ok(v) => v,
                            Err(_) => die!("illegal value for -{}: {}", name, val),
                        }
                    };
                }
                match name {
                    'x' => {
                        for code in val.split(',') {
                            match parse_cheat(code) {
                                Ok(ch) => cli.cheats.push(ch),
                                Err(e) => die!("{}", e),
                            }
                        }
                    }
                    'O' => cli.outfile = Some(val),
                    'c' => cli.control = Some(num!(u8, 16)),
                    's' => cli.start = Some(num!(u16, 16)),
                    'm' => cli.multiload = Some(num!(u8, 16)),
                    'b' => {
                        cli.bank_mode = Some(match BankMode::by_name(&val) {
                            Some(m) => m,
                            None => die!("illegal bankswitch type: {}", val),
                        })
                    }
                    't' => {
                        cli.target = match val.as_str() {
                            "s" => Target::Supercharger,
                            "c" => Target::CuttleCart,
                            _ => die!("type flag 't' must be 's' or 'c'"),
                        }
                    }
                    'f' => cli.speed = Some(num!(u8, 10).min(4)),
                    '0' => {
                        let v = num!(u8, 10);
                        if !(1..=80).contains(&v) {
                            die!("bad zero-bit length {}", v);
                        }
                        cli.zero_len = Some(v);
                    }
                    '1' => {
                        let v = num!(u8, 10);
                        if !(1..=80).contains(&v) {
                            die!("bad one-bit length {}", v);
                        }
                        cli.one_len = Some(v);
                    }
                    'w' => {
                        cli.waveform = match num!(u8, 10) {
                            0 => Waveform::Square,
                            1 => Waveform::Sine,
                            _ => die!("illegal wave form type"),
                        }
                    }
                    'k' => {
                        cli.format = match num!(u8, 10) {
                            0 => Format::Mono22,
                            1 => Format::Mono44,
                            _ => Format::Stereo44,
                        }
                    }
                    'v' => {
                        let x = num!(u8, 10);
                        if !(1..=10).contains(&x) {
                            die!("illegal volume value, must be 1-10");
                        }
                        cli.volume = Some(x);
                    }
                    'H' => {
                        let x: f32 = match val.parse() {
                            Ok(x) => x,
                            Err(_) => die!("illegal header length: {}", val),
                        };
                        if !(0.0 < x && x <= 10.0) {
                            die!("bad header length {}", x);
                        }
                        cli.header_seconds = x;
                    }
                    'i' => {
                        let x: f32 = match val.parse() {
                            Ok(x) => x,
                            Err(_) => die!("illegal clearing tone length: {}", val),
                        };
                        if !(0.0 < x && x <= 10.0) {
                            die!("bad clearing tone length {}", x);
                        }
                        cli.clearing_seconds = x;
                    }
                    'd' => cli.detail = num!(u8, 10).min(3),
                    _ => unreachable!(),
                }
            }
        }
    }

    // display usage if no rom files have been specified
    if files.is_empty() {
        usage(&prog);
        return ExitCode::SUCCESS;
    }

    // process all files specified on the command line
    let mut failed = false;
    for f in &files {
        match process(f, &cli) {
            Ok(msg) => print!("{}", msg),
            Err(e) => {
                eprintln!("{}", e);
                failed = true;
            }
        }
    }
    ExitCode::from(if failed { 1 } else { 0 })
}

/// Derives the output path like the Go original: clean the path (trailing
/// separators), strip the extension (from the last '.' in the final path
/// element) and append the output extension.
fn output_file(rom_file: &str, ext: &str) -> PathBuf {
    let cleaned = if rom_file.len() > 1 {
        rom_file.trim_end_matches('/')
    } else {
        rom_file
    };
    let base = cleaned.rsplit('/').next().unwrap_or(cleaned);
    let cut = match base.rfind('.') {
        Some(i) => cleaned.len() - (base.len() - i),
        None => cleaned.len(),
    };
    PathBuf::from(format!("{}.{}", &cleaned[..cut], ext))
}

/// Applies all size-independent command line settings to a resolved Options.
fn apply_cli(opts: &mut Options, cli: &Cli) {
    if let Some(v) = cli.control {
        opts.config_byte = v;
    }
    if let Some(v) = cli.start {
        opts.entry = v;
    }
    if cli.pack_off {
        opts.pack_blank_pages = false;
    }
    opts.waveform = cli.waveform;
    if let Some(s) = cli.speed {
        opts.speed = s;
    }
    opts.zero_bit_len = cli.zero_len;
    opts.one_bit_len = cli.one_len;
    opts.volume = cli.volume;
    opts.format = cli.format;
    opts.header_seconds = cli.header_seconds;
    opts.clearing_seconds = cli.clearing_seconds;
}

fn process(arg: &str, cli: &Cli) -> Result<String, String> {
    let ext = if cli.raw { "raw" } else { "wav" };
    let parts: Vec<&str> = arg.split('+').collect();
    let first = parts[0];
    let base = Path::new(first)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| first.to_string());

    // create filename for output file
    let out_file = match &cli.outfile {
        Some(name) => PathBuf::from(name),
        None => output_file(first, ext),
    };

    // check whether output file already exists
    if !cli.overwrite && std::fs::metadata(&out_file).is_ok() {
        return Err(format!("{} already exists", base));
    }

    // read every load's rom in its entirety
    let mut roms = Vec::with_capacity(parts.len());
    for part in &parts {
        roms.push(std::fs::read(part).map_err(|e| format!("{}: {}", part, e))?);
    }

    // apply cheats to the first load's image before anything downstream:
    // patching may affect blank-page packing, so it must precede conversion
    if !cli.cheats.is_empty() {
        apply_cheats(&mut roms[0], &cli.cheats).map_err(|e| format!("{}: {}", parts[0], e))?;
    }

    // resolve per-load options: size-dependent defaults, then command line
    // overrides; chained loads count their multiload byte up from the base
    let mut loads = Vec::with_capacity(parts.len());
    for (i, rom) in roms.iter().enumerate() {
        let mut opts = match cli.target {
            Target::Supercharger => Options::for_rom(rom),
            Target::CuttleCart => Options::for_rom_cc(rom, cli.bank_mode),
        }
        .map_err(|e| format!("{} skipped: {}", parts[i], e))?;
        apply_cli(&mut opts, cli);
        let base_multi = cli.multiload.unwrap_or(0);
        if i > 0 || cli.multiload.is_some() {
            opts.multiload = base_multi.wrapping_add(i as u8);
        }
        loads.push(Load::new(rom, opts));
    }

    // create output file
    let mut w = std::fs::File::create(&out_file).map_err(|e| format!("{}: {}", base, e))?;

    // convert rom data to output file
    let result = if cli.raw {
        convert_raw_multi(&loads, &mut w)
    } else {
        convert_multi(&loads, &mut w)
    };
    let reports = result.map_err(|e| format!("{}: {}", base, e))?;

    let mut out = String::new();
    for (i, report) in reports.iter().enumerate() {
        if cli.detail == 0 {
            continue;
        }
        out.push_str(&format!("{} converted\n{}", parts[i], report));
        if cli.detail >= 2 {
            out.push_str(&report.summary());
            out.push('\n');
            // widths are tape-wide (single encoding), so print once
            if i == 0 {
                out.push_str(&signal_info(&loads[i].options).to_string());
            }
        }
        if cli.detail >= 3 {
            out.push_str(&report.block_details());
        }
    }
    if cli.detail >= 1 && !cli.cheats.is_empty() {
        for ch in &cli.cheats {
            let plural = if ch.count == 1 { "byte" } else { "bytes" };
            out.push_str(&format!(
                "\tcheat: {} {} of ${:02x} at ${:04x}\n",
                ch.count, plural, ch.value, ch.addr
            ));
        }
    }
    Ok(out)
}
