//! Per-device custom `El::shader` pipeline + failure cache and cross-window completion wake
//! broadcast on [`DevicePipelineCache`].

use std::sync::{Arc, Weak};

use rune_core::live::Wake;

use super::{DevicePipelineCache, ElementShaderPipelineKey};
use crate::element_shader::ShaderStatus;

fn take_watchers(
    watchers: &mut Vec<(ElementShaderPipelineKey, Vec<Weak<Wake>>)>,
    key: ElementShaderPipelineKey,
) -> Vec<Arc<Wake>> {
    let Some(pos) = watchers.iter().position(|(k, _)| *k == key) else {
        return Vec::new();
    };
    let (_, list) = watchers.swap_remove(pos);
    list.into_iter().filter_map(|w| w.upgrade()).collect()
}

impl DevicePipelineCache {
    /// Retrieves a validated custom `El::shader` pipeline from the per-device LRU cache,
    /// refreshing its recency.
    pub fn get_element_shader_pipeline(
        &self,
        key: ElementShaderPipelineKey,
    ) -> Option<rune_gpu::RenderPipeline> {
        self.write_unsynced(|s| s.element_shader_pipelines.get(&key)).flatten()
    }

    /// Returns whether `key` is recorded as failed in the per-device LRU cache, refreshing its
    /// recency.
    pub fn is_element_shader_failed(&self, key: ElementShaderPipelineKey) -> bool {
        self.write_unsynced(|s| s.element_shader_failed.get(&key).is_some()).unwrap_or(false)
    }

    /// Non-blocking settled status (`Ready`, `Failed`, or `Pending`) for `key` in the per-device
    /// cache.
    pub fn element_shader_status(&self, key: ElementShaderPipelineKey) -> ShaderStatus {
        self.write_unsynced(|s| {
            if s.element_shader_pipelines.get(&key).is_some() {
                ShaderStatus::Ready
            } else if s.element_shader_failed.get(&key).is_some() {
                ShaderStatus::Failed
            } else {
                ShaderStatus::Pending
            }
        })
        .unwrap_or(ShaderStatus::Pending)
    }

    /// Inserts a validated custom `El::shader` pipeline into the per-device LRU cache, dropping
    /// any displaced, evicted, or post-eviction handle and notifying any sibling watchers strictly
    /// outside `store`'s lock.
    pub fn put_element_shader_pipeline(
        &self,
        key: ElementShaderPipelineKey,
        value: rune_gpu::RenderPipeline,
    ) {
        let mut value = Some(value);
        let mut wakes = Vec::new();
        let displaced = self.write(|s| {
            s.element_shader_failed.remove(&key);
            wakes = take_watchers(&mut s.element_shader_watchers, key);
            s.element_shader_pipelines.insert(key, value.take().expect("value taken once"))
        });
        drop((displaced, value));
        for wake in wakes {
            wake.notify();
        }
    }

    /// Records a failed custom `El::shader` compilation in the per-device bounded LRU cache
    /// (without occupying or displacing valid pipeline slots) and notifies any sibling watchers
    /// outside `store`'s lock.
    pub fn put_element_shader_failed(&self, key: ElementShaderPipelineKey) {
        let mut wakes = Vec::new();
        self.write(|s| {
            if s.element_shader_pipelines.get(&key).is_some() {
                return;
            }
            s.element_shader_failed.insert(key, ());
            wakes = take_watchers(&mut s.element_shader_watchers, key);
        });
        for wake in wakes {
            wake.notify();
        }
    }

    /// Synchronizes `wake`'s watched shader hashes for `format` on this device cache: removes
    /// `wake` from any key no longer watched (or on another format), prunes dead weak watchers,
    /// and registers `wake` for every still-`Pending` watched key so completion on any sibling
    /// renderer sharing this device wakes `wake`.
    pub fn sync_element_shader_watchers(
        &self,
        format: rune_gpu::TextureFormat,
        watched_hashes: &[u64],
        wake: &Arc<Wake>,
    ) {
        let wake_ptr = Arc::as_ptr(wake);
        let mut dropped = Vec::new();
        self.write(|s| {
            for (key, list) in &mut s.element_shader_watchers {
                let keep_self =
                    key.format == format && watched_hashes.contains(&key.content_hash);
                let mut i = 0;
                while i < list.len() {
                    let dead = list[i].strong_count() == 0;
                    let remove_self = !keep_self && std::ptr::eq(list[i].as_ptr(), wake_ptr);
                    if dead || remove_self {
                        dropped.push(list.swap_remove(i));
                    } else {
                        i += 1;
                    }
                }
            }
            s.element_shader_watchers.retain(|(_, list)| !list.is_empty());

            for &hash in watched_hashes {
                let key = ElementShaderPipelineKey { content_hash: hash, format };
                if s.element_shader_pipelines.get(&key).is_some()
                    || s.element_shader_failed.get(&key).is_some()
                {
                    continue;
                }
                if let Some((_, list)) =
                    s.element_shader_watchers.iter_mut().find(|(k, _)| *k == key)
                {
                    if !list.iter().any(|w| std::ptr::eq(w.as_ptr(), wake_ptr)) {
                        list.push(Arc::downgrade(wake));
                    }
                } else {
                    s.element_shader_watchers.push((key, vec![Arc::downgrade(wake)]));
                }
            }
        });
        drop(dropped);
    }

    /// Detaches `wake` from every watched element shader key on this device cache (called when the
    /// last reader unsubscribes or when the renderer tears down).
    pub fn detach_element_shader_wake(&self, wake: &Arc<Wake>) {
        let wake_ptr = Arc::as_ptr(wake);
        let mut dropped = Vec::new();
        self.write(|s| {
            for (_, list) in &mut s.element_shader_watchers {
                let mut i = 0;
                while i < list.len() {
                    if list[i].strong_count() == 0 || std::ptr::eq(list[i].as_ptr(), wake_ptr) {
                        dropped.push(list.swap_remove(i));
                    } else {
                        i += 1;
                    }
                }
            }
            s.element_shader_watchers.retain(|(_, list)| !list.is_empty());
        });
        drop(dropped);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn element_shader_pipeline_count(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.store.lock().unwrap_or_else(|e| e.into_inner()).element_shader_pipelines.len()
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.store.borrow().element_shader_pipelines.len()
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn element_shader_failed_count(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.store.lock().unwrap_or_else(|e| e.into_inner()).element_shader_failed.len()
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.store.borrow().element_shader_failed.len()
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn element_shader_watcher_count(&self, key: ElementShaderPipelineKey) -> usize {
        let count_in = |s: &super::Store| {
            s.element_shader_watchers
                .iter()
                .find(|(k, _)| *k == key)
                .map_or(0, |(_, list)| list.iter().filter(|w| w.strong_count() > 0).count())
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            count_in(&self.store.lock().unwrap_or_else(|e| e.into_inner()))
        }
        #[cfg(target_arch = "wasm32")]
        {
            count_in(&self.store.borrow())
        }
    }
}
