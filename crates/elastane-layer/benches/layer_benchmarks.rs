use std::sync::Arc;

use criterion::{Criterion, black_box, criterion_group, criterion_main};
use grafeo::GrafeoDB;

use elastane_core::{Layer, LayerId, Priority};
use elastane_layer::SeparateDbLayer;

fn layer(name: &str, priority: i32) -> SeparateDbLayer {
    let id = LayerId::new(name).unwrap();
    SeparateDbLayer::new_in_memory(id, Priority::new(priority))
}

fn seed_layer(layer: &SeparateDbLayer, count: usize) {
    for i in 0..count {
        layer
            .insert(&format!(
                "INSERT (:Item {{canonical_id: 'item-{i}', name: 'item_{i}', idx: {i}}})"
            ))
            .unwrap();
    }
}

// ── Session creation throughput ─────────────────────────────────

fn bench_session_creation(c: &mut Criterion) {
    let db = Arc::new(GrafeoDB::new_in_memory());

    c.bench_function("session_creation", |b| {
        b.iter(|| {
            let session = db.session();
            black_box(session);
        });
    });
}

// ── Single-layer read query throughput ──────────────────────────

fn bench_single_layer_read(c: &mut Criterion) {
    let l = layer("read_bench", 0);
    seed_layer(&l, 100);

    let mut group = c.benchmark_group("single_layer_read");

    group.bench_function("node_count", |b| {
        b.iter(|| black_box(l.node_count().unwrap()));
    });

    group.bench_function("nodes_by_label", |b| {
        b.iter(|| black_box(l.nodes_by_label("Item").unwrap()));
    });

    group.bench_function("node_by_canonical_id", |b| {
        b.iter(|| black_box(l.node_by_canonical_id("item-50").unwrap()));
    });

    group.bench_function("execute_query", |b| {
        b.iter(|| black_box(l.execute_query("MATCH (n:Item) WHERE n.idx > 90 RETURN n").unwrap()));
    });

    group.finish();
}

// ── Multi-layer concurrent read throughput ──────────────────────

fn bench_multi_layer_concurrent_read(c: &mut Criterion) {
    let layers: Vec<Arc<SeparateDbLayer>> = (0..4)
        .map(|i| {
            let l = layer(&format!("concurrent_{i}"), i);
            seed_layer(&l, 100);
            Arc::new(l)
        })
        .collect();

    c.bench_function("multi_layer_concurrent_node_count", |b| {
        b.iter(|| {
            std::thread::scope(|s| {
                let handles: Vec<_> = layers
                    .iter()
                    .map(|l| {
                        let l = Arc::clone(l);
                        s.spawn(move || black_box(l.node_count().unwrap()))
                    })
                    .collect();

                for h in handles {
                    h.join().unwrap();
                }
            });
        });
    });
}

criterion_group!(
    benches,
    bench_session_creation,
    bench_single_layer_read,
    bench_multi_layer_concurrent_read,
);
criterion_main!(benches);
