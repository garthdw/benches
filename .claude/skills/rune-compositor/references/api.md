# Compositor, Frame and EffectSite

## Compositor trait

- `render(&mut self, &mut Frame<S>)`, required. Runs after `Runtime::frame` built the instances.
- `release_gpu(&mut self)`, default no-op. Called right after Rune drops its device and before it makes a replacement: drop everything made on the old device.
- `trim_caches(&mut self, CacheTrim) -> bool`, default no-op returning false. Called on the main thread outside any frame: `CacheTrim::Active` on the window's periodic soft trim while drawing, `Rest { all }` at idle rest (`all: false`) or when unseen or hidden (`all: true`), `MemoryWarning { all }` on an OS memory-pressure warning. Drop cold textures, buffers and offscreen targets, and return true if any GPU resource went, so the host polls the device once to retire them. `CacheTrim` is `#[non_exhaustive]`.
- `features() -> wgpu::Features`, optional device features. Default empty. There's no wgpu backend left to switch to, so a feature outside the native Metal set (see [metal-backend.md](metal-backend.md)) is simply missing from the device; experimental bits are dropped unless the app opts in with `App::gpu_experimental_features`. Check `f.device.features()`.
- `supports_cpu()`/`render_cpu(&mut CpuFrame)`, default false and `draw_ui`: CPU-painted frames, which need Rune's `cpu-boot`; Benches has neither. `offscreen_wake`/`offscreen_wake_finished` (default idle) serve work on app wakes without a frame; Benches doesn't use them.
- `animating() -> bool`, default false. True keeps the display link running. Leave it false for a terminal: frames come from `poll` and wakes. To redraw once GPU work finishes, wait on a worker with a `GpuHandle` and wake the window, rather than holding this true.
- `draws_own() -> bool`, default true. False tells the window the last frame drew nothing beyond `Frame::draw_ui`, so a due timer whose frame would build the same instances draws nothing. Leave it true while the terminal slot is drawn. While it's true every window frame draws whole, unless the compositor opts in to `partial_frames`, and a quiet timer wake never skips acquiring a drawable, so Rune's resting-window savings for unchanged timer wakes don't reach Benches' windows.
- `partial_frames() -> bool`, default false. True lets a frame redraw only its changed regions, if `render` calls `f.effects_unchanged()` before drawing whenever every slot paints what it did last frame. The draw hook then runs only for slots a changed region reaches, so per-frame bookkeeping doesn't belong in it. Hooks must keep inside `site.scissor`. Benches returns true and does its bookkeeping over `f.ui.effect_sites()` before drawing. Window frames only: headless runs draw whole. With Rune's `frame-profile` feature, `RUNE_FRAME_LOG=FILE` logs each frame's `damage`, or in `whole` why it drew everything; `RUNE_WHOLE_FRAMES=1` turns partial frames off. A slot with `effect_backdrop`, or a `clear` other than the window's, also draws whole.
- Partial frames on Apple Silicon need a kept copy of the last frame, so the renderer caps them by target size (width x height x bytes per pixel). Over 8 MiB: always whole (`whole` says `apple tbdr size`). That is about 2.1 M device px at 4 bytes, so a 1920x1280 target, and most Retina Benches windows (1000x700 points is 2000x1400 px), never go partial on Apple Silicon; check partial-frame behaviour in a smaller window. Up to 8 MiB: 2 priming frames. The copy is dropped after 16 whole frames in a row, after 2 seconds (or 16 drawn frames) without a partial one on the periodic active trim, or when the window rests. `App::retain_large_damage(true)` lifts the 8 MiB cap for a window (Benches doesn't set it); `RUNE_WHOLE_FRAMES=1` still wins.
- Partial frames on integrated GPUs (Intel Gen12+, AMD APUs; not Apple Silicon or low-fill-rate ones), targets of 4 MiB and up: after 8 partial frames in a row redrawing over 28% of the target, any frame over 22% draws whole, until 4 in a row stay at or below that. Heavy terminal output can trip it.
- Unfocused windows: one that loses focus with a live copy keeps drawing partial frames past the usual 2 seconds while its partial frames come at least 4 Hz (at most 250 ms apart), so a busy unfocused terminal stays partial and a 1-2 Hz cursor blink lets it lapse to whole. Once the copy has gone, Rune's 4 Hz re-arm of a cold unfocused window skips windows with an active compositor, so a Benches window that went cold unfocused draws whole (`whole` says `unfocused`) until it's focused again.
- `summary(&mut self, &Device) -> Option<String>`, printed after a headless run.

## Frame

`device, queue, encoder, target, format, size (device px), dt, update_ms, rt: &mut Runtime<S>, ui: &mut Renderer`.

- `size` never exceeds the device's `max_texture_dimension_2d`: a window surface is clamped to it, and a resize past it keeps the previous drawable and viewport. A minimised or 0x0 window skips the frame before acquiring, so `render` never sees a zero size.
- `f.device_key()`: the device can change between frames. Rebuild GPU resources when the key changes. Never compare `wgpu::Device`s, whose ids repeat across instances.
- `f.srgb_blend()`.
- `f.gpu_handle() -> Option<GpuHandle>`: the device and queue for worker threads, `None` for a standalone `Renderer`. See below.
- `f.effect_slot(mark)`, `f.effect_slots()` (also on `f.rt`, which borrows only `rt`): the frame's `El::effect` slots in painter order, readable before `prepare_ui`, as `compose::EffectSlot { index, instance, mark, data, rect, scale, opacity, slant, bleed, backdrop }`, for sizing offscreen work from the slot before the pass. `f.ui.effect_sites()`, after `prepare_ui`, adds each slot's resolved `format`, `origin`, `size` and `in_layer` (with `backdrop: None`), skipping slots `draw_with` won't visit.
- `f.pipeline_cache() -> Option<wgpu::PipelineCache>`: Rune's persistent per-device cache, now on macOS too (an `MTLBinaryArchive` in `~/Library/Caches/rune/pipeline-cache/mtl-*.bin`, shared by Rune apps); `None` where the device lacks `PIPELINE_CACHE` or `RUNE_PIPELINE_CACHE=off`. Pass it as a pipeline's `cache`, then call `f.note_pipeline_compiled()` so it saves. Benches builds its pipelines in `prepare` with `cache: None`.
- `f.instance()`, `f.adapter()`: the `rune::wgpu` instance and adapter behind the device, `None` for a standalone `Renderer`. `f.restore_device_callbacks()` reinstalls Rune's device-lost and error callbacks after a compositor replaced them.
- Also on `Frame`, unused by Benches: `window_key()`, `edr_headroom()`, `prepare_ui_lists(..)`, `paint_at_scale`/`paint_rect_at_scale`/`paint_subtree_at_scale` and `draw_ui_at_scale`/`draw_ui_rect_at_scale`/`draw_scaled_range_with` (the UI repainted at another scale into an app texture), and `surface_texture(..)` with Rune's `native-surface` feature.
- `f.request_redraw()`: one follow-up frame, without holding `animating` true.
- `f.fade_stops()`: the frame's packed `ScrollFade::stops`, `[0.0, 0.0]` when no scroller uses them. `draw_ui` and `prepare_ui` hand them to the renderer; see the scroll-fade rule in `SKILL.md`.
- `f.write_buffer(buffer, offset, data)`: `queue.write_buffer` via reused staging. Offset and length must be multiples of 4. It needs the `Frame`, so it isn't usable while `f.ui.effect_sites()` is borrowed or inside the `draw_with` closure; Benches' `prepare` uses `queue.write_buffer`.
- `f.prepare_ui()`: sets the fade stops, effect-backdrop bounds and spatial nodes, and uploads the frame's instances through `Renderer::prepare`, ready for `f.ui.effect_sites()` and `f.ui.draw_with`. Benches' path.
- `f.draw_ui()`: the default frame with no slots handled. It uploads with the crate-private `Renderer::prepare_ui` (not `Frame::prepare_ui`), which on an 8-bit sRGB-blended target rounds flat translucent fills and greyscale glyph ink to bytes before blending, as Rune's CPU painter does (Benches builds without it: no `cpu-boot`). `f.prepare_ui()` leaves that off, so Rune's own chrome in a compositor frame can differ by 1 LSB at the CPU-to-GPU hand-over; nothing a compositor can switch.

`f.ui.draw_with` clears the target. `draw_over_with` and `draw_over_with_backdrop` load it instead, and `draw_with_backdrop_load` takes the `LoadOp`; a `Load` or `DontCare` frame disarms partial frames. Benches doesn't use them.

## EffectSite (argument to the draw closure)

| Field | Meaning |
|---|---|
| `mark` | The `effect(mark)` tag; key per-slot resources on it |
| `instance` | The record; `instance.rect` is `[x, y, w, h]` in device px, window space |
| `data` | `[f32; 4]` from `El::effect_data`; `El::live_effect_data(lane, value)` binds one lane to a `Live` or `Tween`, repainting the slot without a view or layout pass (Benches doesn't use it) |
| `scale` | Device px per point at this slot, including element scales |
| `opacity` | Opacity to apply yourself; 1.0 unless the slot set `effect_applies_opacity(true)` |
| `slant` | Tangent of `El::slant` on the slot (`instance.border[2]`), positive leaning the top edge right, 0.0 upright (always, in Benches); pass to `sd_slanted` in `CLIP_WGSL` |
| `format` | Format of this pass; build a pipeline per format |
| `origin` | Top-left of this pass in window px. Subtract from window coordinates. Non-zero in isolated layers |
| `size` | Pass target size in device px |
| `scissor` | `[x, y, w, h]` Rune set for the slot, in this pass's target px |
| `in_layer` | Drawing into an isolated layer |
| `srgb_blend` | How to encode colours |
| `index` | Position in the painter stream |
| `backdrop` | `Option<&TextureView>`, a copy of the target so far; only when the slot set `effect_backdrop(true)` |
| `fade_stops` | The renderer's packed scroll-fade stops, matching `clip_alpha_stops` in `CLIP_WGSL` |

## GpuHandle

`Clone + Send + Sync`; take one from `f.gpu_handle()` whenever `device_key` changes, or on macOS before the first frame from `rune::prewarm_gpu_with(|gpu| ..)`, which runs on its own thread once the prewarmed device exists (the first window's frames get the same `key` if they draw on it; otherwise the handle reports lost).

- `with(|device, queue| ..) -> Option<R>`: lends both for one closure; `None` once lost. Keep what it makes, not the device.
- `is_lost()`: true after a loss or once Rune lets the device go (replaced, window closed, `GpuLossPolicy::Terminal`). Drop what was made on it; the next frame has a new key and handle.
- `key()`: matches the `Frame::device_key` of frames that can draw what it made.
- `Queue::write_buffer`/`write_texture` from a worker land before the queue's next submission, so the frame that draws a handed-over resource sees its bytes.
