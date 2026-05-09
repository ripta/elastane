//! Benchmarks the cost of scanning representative documents against the
//! vendored gitleaks ruleset.
//!
//! Run with `cargo bench -p elastane-secret-scanner`. Each size benchmark
//! reports `Throughput::Bytes(size)` so criterion's output prints
//! per-byte / per-MiB rates directly.

use criterion::{BenchmarkId, Criterion, Throughput, black_box, criterion_group, criterion_main};

use elastane_secret_scanner::{Ruleset, scan};

const SIZES: &[usize] = &[
    1024,             //   1 KiB
    16 * 1024,        //  16 KiB
    64 * 1024,        //  64 KiB
    256 * 1024,       // 256 KiB
    1024 * 1024,      //   1 MiB
    4 * 1024 * 1024,  //   4 MiB
    16 * 1024 * 1024, //  16 MiB
];

/// Build a synthetic scan input of the given size: natural-language padding
/// peppered with rule-relevant tokens so the keyword prefilter doesn't
/// short-circuit every rule. The mix is deliberately not too dense — most
/// documents do not contain secrets, and a benchmark over a "secrets
/// everywhere" input would over-report per-rule cost.
fn make_input(size: usize) -> String {
    // ~100-byte lorem-style padding chunk.
    const PADDING: &str =
        "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore\n";
    // ~200-byte mix of trigger-keyword bait so the keyword prefilter has work
    // to do on roughly the documents that would matter in practice. None of
    // the surrounding strings are real secrets — the regexes won't actually
    // match without the structured shapes.
    const KEYWORD_BAIT: &str = "
config note: aws/key/token reference; gcp service account; github pat hint;
slack webhook url; stripe live key; twilio sid; jwt header; ssh-rsa private;
";

    let mut buf = String::with_capacity(size);
    while buf.len() < size {
        buf.push_str(PADDING);
        if buf.len() < size {
            buf.push_str(KEYWORD_BAIT);
        }
    }
    buf.truncate(size);
    buf
}

fn bench_scan_by_size(c: &mut Criterion) {
    let ruleset = Ruleset::vendored();
    let mut group = c.benchmark_group("scan_by_size");
    // Reduce sample count for the largest sizes so the benchmark suite
    // finishes in a reasonable time on a developer machine; the smaller
    // sizes use criterion's defaults.
    for &size in SIZES {
        let input = make_input(size);
        group.throughput(Throughput::Bytes(size as u64));
        let label = format_size(size);
        if size >= 4 * 1024 * 1024 {
            group.sample_size(10);
        } else {
            group.sample_size(50);
        }
        group.bench_with_input(BenchmarkId::from_parameter(label), &input, |b, input| {
            b.iter(|| black_box(scan(black_box(input), ruleset)));
        });
    }
    group.finish();
}

fn format_size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{}MiB", bytes / (1024 * 1024))
    } else {
        format!("{}KiB", bytes / 1024)
    }
}

criterion_group!(benches, bench_scan_by_size);
criterion_main!(benches);

// Initial measurements taken on a developer machine (macOS / Apple Silicon)
// against the vendored gitleaks v8.30.1 ruleset. Throughput is essentially
// flat across sizes — dominated by the linear-time regex pass — so the
// per-document latency is the right input to the threshold pick:
//
//   1KiB     ->  204 µs       4.78 MiB/s
//   64KiB    ->  12.2 ms      5.12 MiB/s
//   256KiB   ->  48.7 ms      5.13 MiB/s
//   1MiB     ->  193.8 ms     5.16 MiB/s
//
// Implication for M2: at the proposal's nominal 256 KiB threshold, a sync
// scan blocks the request thread for ~49 ms, which is already material on
// a hot path; 1 MiB blocks for ~200 ms; tens of MiB measure in seconds.
// Re-run the full sweep on the deployment-class hardware before locking
// in the threshold; rerun after every gitleaks bump in case rule mass has
// shifted enough to change the per-byte rate.
