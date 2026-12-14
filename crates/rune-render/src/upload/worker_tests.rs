use super::{UploadJob, UploadJobQueue};

#[derive(Debug, Clone, PartialEq, Eq)]
struct FakeJob {
    label: &'static str,
    source_id: u64,
    tail_level: Option<usize>,
    generation: u64,
    alive: bool,
    published: bool,
}

impl FakeJob {
    fn head(label: &'static str, source_id: u64, generation: u64) -> Self {
        Self {
            label,
            source_id,
            tail_level: None,
            generation,
            alive: true,
            published: false,
        }
    }
}

impl UploadJob for FakeJob {
    fn dedup_key(&self) -> (u64, Option<usize>) {
        (self.source_id, self.tail_level)
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn is_alive(&self) -> bool {
        self.alive
    }

    fn is_already_published(&self, _device_key: u64) -> bool {
        self.published
    }
}

#[test]
fn lifo_queue_pops_newest_viewport_jobs_first() {
    let mut q = UploadJobQueue::default();
    q.push(FakeJob::head("old_card", 1, 1));
    q.push(FakeJob::head("mid_card", 2, 1));
    q.push(FakeJob::head("newest_card", 3, 1));

    let mut batch = Vec::new();
    let mut skipped = Vec::new();
    q.pop_lifo_batch(0, 2, &mut batch, &mut skipped);
    assert!(skipped.is_empty());
    let labels: Vec<_> = batch.iter().map(|j| j.label).collect();
    assert_eq!(labels, vec!["newest_card", "mid_card"]);
    q.finish_keys(batch.iter().map(UploadJob::dedup_key));

    batch.clear();
    q.pop_lifo_batch(0, 2, &mut batch, &mut skipped);
    let labels2: Vec<_> = batch.iter().map(|j| j.label).collect();
    assert_eq!(labels2, vec!["old_card"]);
    q.finish_keys(batch.iter().map(UploadJob::dedup_key));
    assert!(q.is_empty());
    assert_eq!(q.tracked_len(), 0);
}

#[test]
fn lifo_queue_skips_dead_superseded_and_already_published_jobs_with_zero_batch_slots() {
    let mut q = UploadJobQueue::default();
    // Superseded older generation for source 10.
    q.push(FakeJob::head("src10_gen1", 10, 1));
    // Dropped image (scrolled off and handle released).
    q.push(FakeJob {
        alive: false,
        ..FakeJob::head("dead_card", 20, 1)
    });
    // Tail job that was already published concurrently.
    q.push(FakeJob {
        tail_level: Some(2),
        published: true,
        ..FakeJob::head("tail_done", 30, 1)
    });
    // Live older card that must still upload.
    q.push(FakeJob::head("live_old", 40, 1));
    // Newer generation superseding `src10_gen1`.
    q.push(FakeJob::head("src10_gen2", 10, 2));

    let mut batch = Vec::new();
    let mut skipped = Vec::new();
    q.pop_lifo_batch(0, 16, &mut batch, &mut skipped);

    let ran: Vec<_> = batch.iter().map(|j| j.label).collect();
    let skip: Vec<_> = skipped.iter().map(|j| j.label).collect();
    assert_eq!(ran, vec!["src10_gen2", "live_old"]);
    assert_eq!(skip, vec!["tail_done", "dead_card", "src10_gen1"]);
    assert!(q.is_empty());
    // Skipped entries (20, 30) were pruned immediately; only active batch keys (10, 40) remain.
    assert_eq!(q.tracked_len(), 2);

    q.finish_keys(batch.iter().map(UploadJob::dedup_key));
    assert_eq!(q.tracked_len(), 0);

    // After completion, re-uploading the same generation after eviction is allowed.
    batch.clear();
    skipped.clear();
    q.push(FakeJob::head("src10_reupload_gen1", 10, 1));
    q.pop_lifo_batch(0, 16, &mut batch, &mut skipped);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].label, "src10_reupload_gen1");
    assert!(skipped.is_empty());
    q.finish_keys(batch.iter().map(UploadJob::dedup_key));
    assert_eq!(q.tracked_len(), 0);
}

#[test]
fn lifo_queue_keeps_generation_map_bounded_under_sustained_scroll() {
    let mut q = UploadJobQueue::default();
    let mut batch = Vec::new();
    let mut skipped = Vec::new();

    // Prime 2 jobs so the queue stays continuously non-empty across 500 distinct images.
    q.push(FakeJob::head("seed0", 0, 1));
    q.push(FakeJob::head("seed1", 1, 1));

    for id in 2..502u64 {
        q.push(FakeJob::head("card", id, 1));
        batch.clear();
        skipped.clear();
        q.pop_lifo_batch(0, 1, &mut batch, &mut skipped);
        assert_eq!(batch.len(), 1);
        q.finish_keys(batch.iter().map(UploadJob::dedup_key));
        assert!(
            q.tracked_len() <= 3,
            "generation tracking map must stay O(in_flight_jobs) during sustained scroll (len={})",
            q.tracked_len()
        );
    }

    batch.clear();
    q.pop_lifo_batch(0, 16, &mut batch, &mut skipped);
    q.finish_keys(batch.iter().map(UploadJob::dedup_key));
    assert!(q.is_empty());
    assert_eq!(q.tracked_len(), 0);
}