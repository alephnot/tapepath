<p align="center">
  <img src="assets/banner.png" alt="tapepath — Atari 2600 ROM to cassette-tape audio" width="100%">
</p>

Turn Atari 2600 ROM images into audio — the tape path into the Starpath.

The Starpath Supercharger (1982) loads games from cassette tape: a plain
audio cable runs from any sound source to the cartridge, and the boot ROM
in the cartridge decodes the audio into cartridge RAM. tapepath encodes a
ROM image into that audio — a WAV you can play through a headphone jack
into real hardware, or point at an emulator's soundload interface
(Gopher2600, Stella). It also targets the Cuttle Cart, which uses the same
tape format to flash bankswitched ROMs up to 64K.

## Building

```
cargo build --release
```

The binary is `target/release/tapepath`. Zero dependencies; it is both a
CLI tool and a library crate.

## Usage

```
tapepath game.bin              # writes game.wav (speed 0, makewav's SC default)
tapepath -f4 game.bin          # fastest tape speed
tapepath game1.bin game2+game3 # separate tapes, or + to chain multiload
tapepath -x FFC8FF,F01299 game.bin  # apply Cheetah cheat codes
tapepath -d3 game.bin          # verbose: signal analysis, per-page detail
```

`tapepath` with no arguments prints the full flag reference: tape speeds
`-f0..-f4` and custom bit lengths `-0`/`-1`, sine/square `-w`, sample
rates and stereo `-k`, volume `-v`, leader/clearing lengths `-H`/`-i`,
Cuttle Cart bankswitch modes `-b`, header overrides `-c`/`-s`/`-m`,
blank-page packing `-p`, raw bitstream output `-r`.

Input sizes: 2048, 4096, 6144, 8448 or 32767 bytes for the Supercharger;
the Cuttle Cart additionally accepts bankswitched sizes through 64K.
8448- and 32767-byte images are tape containers whose own embedded header
(start address, control byte, bank table, multiload byte) is honored.

## Cheat codes

`-x` applies cheat codes in Bob Colbert's Cheetah format at conversion
time — the patched bytes go into the tape itself, so no runtime patching
hardware or software is needed:

```
tapepath -x FFC8FF game.bin
```

Six hex digits per code: bits of the address (OR'd onto $F000), the value,
and a count of consecutive writes. Comma-separate several codes or repeat
`-x`. Codes are applied before blank-page packing, so even a cheat that
zeroes a page is reflected exactly in the tape stream.

## Signal analysis

`-d2` and up report what the tape actually puts in the air — bit widths in
microseconds, their audio frequencies, and a compatibility margin against
the Supercharger's documented discriminator constraints (one-bits should
run ~90us wider than zero-bits; ratio >= 1.25 preferred):

```
signal: zero 340.1us (2939Hz), one 476.2us (2100Hz)
signal margin: diff 136.1us, ratio 1.40
```

The default speed (0 for the Supercharger, matching makewav) sits
comfortably above the floor. `-f1` tightens the widths to the ~90us
discriminator floor — what decades of makewav tapes used — and `-f2`/
`-f4` narrow the difference below it, predicted unreliable on real
hardware. `-f3` buys ratio margin at some speed cost. Widths below spec
are not a hard limit — the BIOS adapts — so treat the verdict as a
prior, not a verdict on physics.

## Correctness

tapepath is a byte-exact reimplementation everywhere makewav is correct:
every compatible configuration was verified byte-identical against the
compiled makewav 5.0 original — sync, headers, speed bytes, bank bytes,
checksums, page data, all 35 Cuttle Cart modes, embedded containers, and
the `-c`/`-s`/`-m`/`-v`/`-H`/`-0`/`-1` overrides. Where the encoders
diverge, makewav itself is broken upstream (its clearing tone emits the
length variable as constant DC data and corrupts stereo framing; chained
multiload bytes never increment; raw 6K images get an incoherent entry
vector and control byte; oversized embedded page counts read out of
bounds). Each divergence is documented in the crate-level rustdoc.

The audio signal itself is sample-identical to makewav's hardware-proven
output for compatible configurations, and the full playback chain has been
loopback-verified: tapes played through the machine's audio stack and
re-recorded decode byte-exact, at every speed, rate and format.

The test suite (62 tests) roundtrip-decodes generated WAVs through the
same mean-crossing analysis the hardware uses, with golden hashes pinning
the verified output against regressions.

## Performance

Encoding is never the bottleneck. End-to-end (process start to WAV on
disk, identical flags) a 64K Cuttle Cart image takes ~4ms — about 2x
faster than makewav 5.0 on the same input; smaller ROMs are tied at the
~1ms process-startup floor. As a library, `cargo run --release --example
bench` measures the raw encode of a 64K image at ~3.5–3.9 GB/s mono and
~5.1 GB/s stereo (44.1kHz, worst case).

## Credits

tapepath is a Rust port of JetSetIlly's `supercharge` Go package
(https://github.com/JetSetIlly/supercharge), extended with the full
feature set of makewav 4.2/5.0 by Bob Colbert
(https://github.com/8bitworkshop/makewav). The tape format was reverse
engineered and documented in sctech.txt and Kevin Horton's mapper notes;
the discriminator analysis owes the 1997 stella-list thread with Jim
Nitchals. Cheat codes use the published Cheetah format.

License: MIT + No Claude (MITNC-1.0) — MIT-style terms for everyone
except Anthropic, PBC. See LICENSE.
