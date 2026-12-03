//! Benchmark binary for Stage 1b: measures load + parallel index time,
//! line count, peak memory, and average random line fetch time.

use std::env;
use std::hint::black_box;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use lightwrite_core::load_file;

const RANDOM_LOOKUPS: usize = 100_000;

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

#[cfg(target_os = "macos")]
fn peak_memory_bytes() -> Option<u64> {
    // SAFETY: `rusage` is a plain C struct safe to zero-initialize; `getrusage` writes into it.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) == 0 {
            // On macOS, `ru_maxrss` is reported in bytes.
            Some(usage.ru_maxrss as u64)
        } else {
            None
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn peak_memory_bytes() -> Option<u64> {
    // SAFETY: `rusage` is a plain C struct safe to zero-initialize; `getrusage` writes into it.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) == 0 {
            // On Linux and BSDs, `ru_maxrss` is reported in kilobytes.
            Some((usage.ru_maxrss as u64) * 1024)
        } else {
            None
        }
    }
}

#[cfg(windows)]
fn peak_memory_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // SAFETY: `PROCESS_MEMORY_COUNTERS` is a plain C struct; `cb` is set to its exact byte size,
    // and `GetCurrentProcess()` returns a valid pseudo-handle for the current process.
    unsafe {
        let mut pmc: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) != 0 {
            Some(pmc.PeakWorkingSetSize as u64)
        } else {
            None
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn peak_memory_bytes() -> Option<u64> {
    None
}

fn format_mib(bytes: u64) -> String {
    format!("{:.2} MiB ({bytes} B)", bytes as f64 / (1024.0 * 1024.0))
}

fn main() -> ExitCode {
    let Some(arg) = env::args_os().nth(1) else {
        eprintln!("Usage: bench_load <file>");
        return ExitCode::FAILURE;
    };
    let path = PathBuf::from(arg);

    let t0 = Instant::now();
    let loaded = match load_file(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("failed to load {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let load_elapsed = t0.elapsed();
    let peak_after_load = peak_memory_bytes();

    let line_count = loaded.buffer.line_count();
    let mut rng = SplitMix64::new(0x1234_5678_9ABC_DEF0);
    let t1 = Instant::now();
    let mut checksum = 0usize;
    for _ in 0..RANDOM_LOOKUPS {
        let line = (rng.next() as usize) % line_count;
        let bytes = loaded.buffer.line_bytes(line);
        checksum = checksum
            .wrapping_add(bytes.len())
            .wrapping_add(bytes.first().copied().unwrap_or(0) as usize);
    }
    let lookup_elapsed = t1.elapsed();
    black_box(checksum);
    let peak_after_lookup = peak_memory_bytes();

    let avg_ns = lookup_elapsed.as_secs_f64() * 1e9 / RANDOM_LOOKUPS as f64;

    println!("file: {}", path.display());
    println!(
        "size: {} bytes (mapped={}, indexed={})",
        loaded.buffer.len(),
        loaded.buffer.is_mapped(),
        loaded.buffer.has_index()
    );
    println!(
        "encoding: {} (bom={}, eol={}, mixed={}, invalid={})",
        loaded.encoding.display_name(),
        loaded.has_bom,
        loaded.line_ending.display_name(),
        loaded.mixed_line_endings,
        loaded.invalid_sequences
    );
    println!(
        "load + index: {:.3} ms ({:.3} s)",
        load_elapsed.as_secs_f64() * 1e3,
        load_elapsed.as_secs_f64()
    );
    println!("lines: {line_count}");
    if let Some(bytes) = peak_after_load {
        println!("peak memory (after load): {}", format_mib(bytes));
    }
    if let Some(bytes) = peak_after_lookup {
        println!("peak memory (after random read): {}", format_mib(bytes));
    }
    println!(
        "random {RANDOM_LOOKUPS} line reads: total {:.3} ms, avg {:.1} ns ({:.3} us)",
        lookup_elapsed.as_secs_f64() * 1e3,
        avg_ns,
        avg_ns / 1e3
    );

    ExitCode::SUCCESS
}
