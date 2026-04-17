use std::sync::Arc;

use criterion::{Criterion, black_box, criterion_group, criterion_main};

use elastane_core::{ConflictPolicy, LayerId, Priority};
use elastane_engine::LayerStack;
use elastane_layer::SeparateDbLayer;

fn layer(name: &str, priority: i32) -> SeparateDbLayer {
    let id = LayerId::new(name).unwrap();
    SeparateDbLayer::new_in_memory(id, Priority::new(priority))
}

fn seed_layer(layer: &SeparateDbLayer, prefix: &str, count: usize) {
    for i in 0..count {
        layer
            .insert(&format!(
                "INSERT (:Item {{canonical_id: '{prefix}-{i}', name: 'item_{i}', updated_at: {i}}})"
            ))
            .unwrap();
    }
}

fn build_stack(layer_count: usize, nodes_per_layer: usize) -> LayerStack {
    let mut stack = LayerStack::new();
    for i in 0..layer_count {
        let l = layer(&format!("layer_{i}"), i as i32);
        seed_layer(&l, &format!("L{i}"), nodes_per_layer);
        stack.add_layer(Box::new(l));
    }
    stack
}

/// Build a stack where every layer has the same canonical_ids (full overlap).
fn build_overlapping_stack(layer_count: usize, nodes_per_layer: usize) -> LayerStack {
    let mut stack = LayerStack::new();
    for i in 0..layer_count {
        let l = layer(&format!("layer_{i}"), i as i32);
        seed_layer(&l, "shared", nodes_per_layer);
        stack.add_layer(Box::new(l));
    }
    stack
}

/// Build a stack with a given overlap ratio (0.0 = unique, 1.0 = fully overlapping).
fn build_partial_overlap_stack(
    layer_count: usize,
    nodes_per_layer: usize,
    overlap_ratio: f64,
) -> LayerStack {
    let shared_count = (nodes_per_layer as f64 * overlap_ratio) as usize;
    let unique_count = nodes_per_layer - shared_count;

    let mut stack = LayerStack::new();
    for i in 0..layer_count {
        let l = layer(&format!("layer_{i}"), i as i32);
        // Shared canonical_ids across layers.
        seed_layer(&l, "shared", shared_count);
        // Unique canonical_ids per layer.
        seed_layer(&l, &format!("L{i}"), unique_count);
        stack.add_layer(Box::new(l));
    }
    stack
}

const QUERY: &str = "MATCH (n:Item) RETURN n";

// ── Fan-out by layer count ────────────────────────────────────

fn bench_fan_out_by_layer_count(c: &mut Criterion) {
    let mut group = c.benchmark_group("fan_out_by_layer_count");

    for layer_count in [2, 5, 10] {
        let stack = build_stack(layer_count, 50);

        group.bench_function(&format!("{layer_count}_layers"), |b| {
            b.iter(|| black_box(stack.query(QUERY).unwrap()));
        });
    }

    group.finish();
}

// ── Fan-out by result size ────────────────────────────────────

fn bench_fan_out_by_result_size(c: &mut Criterion) {
    let mut group = c.benchmark_group("fan_out_by_result_size");

    for result_size in [10, 50, 200] {
        let stack = build_stack(5, result_size);

        group.bench_function(&format!("{result_size}_per_layer"), |b| {
            b.iter(|| black_box(stack.query(QUERY).unwrap()));
        });
    }

    group.finish();
}

// ── Conflict policy comparison ────────────────────────────────

fn bench_conflict_policy_comparison(c: &mut Criterion) {
    let mut group = c.benchmark_group("conflict_policy");

    // Use overlapping canonical_ids to exercise dedup logic.
    let mut stack = build_overlapping_stack(5, 50);

    stack.set_conflict_policy(ConflictPolicy::HigherPriorityWins);
    group.bench_function("higher_priority_wins", |b| {
        b.iter(|| black_box(stack.query(QUERY).unwrap()));
    });

    stack.set_conflict_policy(ConflictPolicy::MostRecentWins);
    group.bench_function("most_recent_wins", |b| {
        b.iter(|| black_box(stack.query(QUERY).unwrap()));
    });

    stack.set_conflict_policy(ConflictPolicy::ReturnAll);
    group.bench_function("return_all", |b| {
        b.iter(|| black_box(stack.query(QUERY).unwrap()));
    });

    stack.set_conflict_policy(ConflictPolicy::Custom(Arc::new(|candidates| candidates[0].clone())));
    group.bench_function("custom_pick_first", |b| {
        b.iter(|| black_box(stack.query(QUERY).unwrap()));
    });

    group.finish();
}

// ── Deduplication ratio impact ────────────────────────────────

fn bench_dedup_ratio(c: &mut Criterion) {
    let mut group = c.benchmark_group("dedup_ratio");

    for (label, ratio) in [("0pct_overlap", 0.0), ("50pct_overlap", 0.5), ("100pct_overlap", 1.0)] {
        let stack = build_partial_overlap_stack(5, 50, ratio);

        group.bench_function(label, |b| {
            b.iter(|| black_box(stack.query(QUERY).unwrap()));
        });
    }

    group.finish();
}

criterion_group!(
    benches,
    bench_fan_out_by_layer_count,
    bench_fan_out_by_result_size,
    bench_conflict_policy_comparison,
    bench_dedup_ratio,
);
criterion_main!(benches);
