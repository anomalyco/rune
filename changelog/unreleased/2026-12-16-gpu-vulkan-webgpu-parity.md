- **Direct Vulkan WebGPU parity for buffers, textures, views, and queue polling.**
  `rune-gpu`'s direct Vulkan backend now validates buffer descriptors (preserving exact
  `size == 0` lengths while padding `VkBuffer` creation to 4 bytes), enforces `MapMode`
  against `MAP_READ`/`MAP_WRITE`, short-circuits `create_buffer_init` on invalid buffers,
  schedules `map_buffer_on_submit` at the exact submission serial ahead of
  `on_submitted_work_done`, fails deferred maps outside `submit_lock` on rejected submits,
  returns `PollError::WrongSubmissionIndex` for future serials, bounds
  `poll(Wait { submission_index: Some(s) })` retirement to `s`, avoids invoking device-lost
  callbacks while holding `submit_lock` in swapchain discard, lazily zero-initializes owned
  device-local textures (including compressed textures via a 256 KiB upload strip) using
  `Weak` tracking so dropped textures still free immediately, and validates `create_texture`
  and `create_view` descriptors (with `EXTENDED_USAGE`, `VkImageFormatListCreateInfo`,
  WebGPU default `array_layer_count`, parent `VkFormat` retention for depth/stencil aspect
  views, and `VkImageViewUsageCreateInfo` usage narrowing).
