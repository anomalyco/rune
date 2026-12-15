//! Non-blocking readiness queries and watched-shader wake coordination for custom element shaders.

use super::{Cache, CompileState, ShaderSpec, ShaderStatus};

impl Cache {
    /// Non-blocking readiness status for `hash` in this cache or the shared per-device cache
    /// (covering both `Ready` and `Failed` outcomes published by sibling renderers).
    pub fn status_of_hash(&self, device: &rune_gpu::Device, hash: u64) -> ShaderStatus {
        if let Some(entry) = self.entries.iter().find(|e| e.hash == hash) {
            match entry.state {
                CompileState::Working(_) => return ShaderStatus::Ready,
                CompileState::Broken => return ShaderStatus::Failed,
                #[cfg(target_arch = "wasm32")]
                CompileState::Checking(_) => {}
                #[cfg(not(target_arch = "wasm32"))]
                CompileState::Checking => {}
            }
        }
        let key = crate::pipelines::cache::ElementShaderPipelineKey {
            content_hash: hash,
            format: self.format,
        };
        crate::pipelines::cache::for_device(device)
            .map_or(ShaderStatus::Pending, |c| c.element_shader_status(key))
    }

    /// Yields every settled (`Ready` or `Failed`) shader content hash stored in this cache.
    pub fn settled_statuses(&self) -> impl Iterator<Item = (u64, ShaderStatus)> + '_ {
        self.entries.iter().filter_map(|e| match e.state {
            CompileState::Working(_) => Some((e.hash, ShaderStatus::Ready)),
            CompileState::Broken => Some((e.hash, ShaderStatus::Failed)),
            #[cfg(target_arch = "wasm32")]
            CompileState::Checking(_) => None,
            #[cfg(not(target_arch = "wasm32"))]
            CompileState::Checking => None,
        })
    }
}

impl crate::Renderer {
    /// Non-blocking compilation readiness status for custom element shader `spec` on this
    /// renderer's active layer format (including the shared per-device pipeline cache).
    pub fn shader_status(&self, device: &rune_gpu::Device, spec: &ShaderSpec) -> ShaderStatus {
        self.shader_status_by_hash(device, spec.content_hash())
    }

    /// Non-blocking compilation readiness status for a shader content hash on this renderer's
    /// active layer format (including the shared per-device pipeline cache).
    pub fn shader_status_by_hash(&self, device: &rune_gpu::Device, hash: u64) -> ShaderStatus {
        if let Some(cache) = &self.layers.element_shaders {
            return cache.status_of_hash(device, hash);
        }
        let key = crate::pipelines::cache::ElementShaderPipelineKey {
            content_hash: hash,
            format: self.layer_format(),
        };
        crate::pipelines::cache::for_device(device)
            .map_or(ShaderStatus::Pending, |c| c.element_shader_status(key))
    }

    fn drain_element_shaders(&mut self) {
        let Some(cache) = &mut self.layers.element_shaders else {
            return;
        };
        #[cfg(target_arch = "wasm32")]
        {
            cache.poll_checks();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            cache.poll_worker(&mut self.element_shader_worker);
        }
    }

    /// Drains settled async element-shader compilations and reports every settled status plus the
    /// current status of each `watched` shader hash to `report`.
    pub fn sync_element_shader_statuses(
        &mut self,
        device: &rune_gpu::Device,
        watched: &[u64],
        report: &mut dyn FnMut(u64, ShaderStatus),
    ) {
        if !watched.is_empty() || self.layers.element_shaders.is_some() {
            super::hooks::register_element_shader_render();
        }
        self.drain_element_shaders();
        if let Some(cache) = &self.layers.element_shaders {
            for (hash, status) in cache.settled_statuses() {
                report(hash, status);
            }
        }
        for &hash in watched {
            report(hash, self.shader_status_by_hash(device, hash));
        }
    }

    /// Synchronizes the watched shader hashes on this renderer's background worker and the shared
    /// per-device cache: detaches wakes when readers unsubscribe, attaches `frame_wake` to any
    /// matching queued, in-flight, or cross-window compilations, and reports any watched hash that
    /// is already settled (`Ready` or `Failed`).
    pub fn watch_element_shaders(
        &mut self,
        device: &rune_gpu::Device,
        watched: &[u64],
        report: &mut dyn FnMut(u64, ShaderStatus),
    ) {
        if !watched.is_empty() || self.layers.element_shaders.is_some() {
            super::hooks::register_element_shader_render();
        }
        let layer_fmt = self.layer_format();
        #[cfg(not(target_arch = "wasm32"))]
        self.element_shader_worker.set_watched_hashes(watched);
        self.element_shader_worker.sync_shared_watchers(
            device,
            layer_fmt,
            watched,
            self.frame_wake.as_ref(),
        );
        if watched.is_empty() {
            return;
        }
        self.drain_element_shaders();
        for &hash in watched {
            #[cfg(not(target_arch = "wasm32"))]
            let status = {
                let mut current = self.shader_status_by_hash(device, hash);
                if current == ShaderStatus::Pending
                    && let Some(wake) = &self.frame_wake
                {
                    let key = crate::pipelines::cache::ElementShaderPipelineKey {
                        content_hash: hash,
                        format: layer_fmt,
                    };
                    if self.element_shader_worker.attach_wake(key, wake) {
                        self.drain_element_shaders();
                        current = self.shader_status_by_hash(device, hash);
                    }
                }
                current
            };
            #[cfg(target_arch = "wasm32")]
            let status = self.shader_status_by_hash(device, hash);
            if status != ShaderStatus::Pending {
                report(hash, status);
            }
        }
    }
}
