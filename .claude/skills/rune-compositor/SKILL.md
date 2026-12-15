---
name: rune-compositor
description: Rune's custom GPU drawing contract as used by Benches - Compositor, Frame, effect slots, EffectSite, sRGB handling, device changes. Use when changing render.rs or cell.wgsl, or adding GPU-drawn surfaces, instead of reading the Rune source.
---

# Rune compositor and effect slots

Verified against Rune rev `3b71da0` (wgpu `~30.0.1`; Benches locks wgpu 30.0.1, Rune's vendored copy, patched in with its wgpu-hal and naga 30.0.1). Benches builds Rune with `default-features = false` plus `metal-backend` and `metal-wgsl-compiler`, so no `wgpu-metal-fallback`, `gles`, `cpu-boot` or `metal-ray-query`. If the pin or features have moved, check anything you rely on.

## Pattern

An element reserves space with `effect(MARK)`; a `Compositor` paints there, inside Rune's own render pass.

```rust
impl Compositor<State> for TerminalCompositor {
    fn render(&mut self, f: &mut Frame<'_, State>) {
        let key = f.device_key();
        if self.gpu.as_ref().is_none_or(|gpu| gpu.key != key) {
            self.gpu = Some(Gpu::new(f.device, key));
        }
        f.prepare_ui(); // before anything borrows `f.rt` or `f.ui`
        let (device, queue, clear) = (f.device, f.queue, f.rt.clear_color());
        let mut changed = false;
        for site in &f.ui.effect_sites() {
            changed |= self.prepare(device, queue, &f.rt.state, site);
        }
        if !changed {
            f.effects_unchanged(); // with `partial_frames`, only changed regions redraw
        }
        f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| self.draw(pass, site));
    }
}
```

Register with `App::new(spec).compositor(..)`. It runs in the window and in headless `--snap` alike.

## Rules

- **Colour encoding:** use `site.srgb_blend`, never `format.is_srgb()`: an isolated layer is 8-bit on an 8-bit target (usually the target's own format) but `Rgba16Float` on an HDR or wide-colour one, which is neither. True: output sRGB-encoded values. False: output linear (`rune::color::srgb_decode`). Output is premultiplied; Benches uses `BlendState::PREMULTIPLIED_ALPHA_BLENDING`.
- **Clipping:** Rune sets the scissor to the slot's clip rect before calling you, so overdraw stays inside the slot. Inside an inline scope (a slot under a rounded clipping ancestor, whose `clip` keeps only the mask) the scissor is that rect intersected with the scope's. A slot clipped away entirely gets no call; after it the viewport is reset to the full target and the scissor to the scope's (or none).
- **Slant:** `El::slant(radians)` on the effect element leans the slot; the hook only gets the tangent as `site.slant` (scissor stays the upright rect) and must cut its own parallelogram, e.g. with `sd_slanted` from `rune::render::CLIP_WGSL` prepended to its WGSL. Benches never slants the terminal slot and doesn't prepend `CLIP_WGSL`; if it ever does, cell.wgsl's names (`vs`, `fs`, `fs_image`, `srgb_decode`, `MODE_*`) don't clash with CLIP's (`sd_continuous`, `sd_rounded`, `sd_slanted`, `ramp`, `ramp_stops`, `unpack_clip_radii`, `unpack_f16`, `unpack_f16x2`, `clip_alpha`, `clip_alpha_stops`, `hole_alpha`, `wrap_texel`, `srgb_encode`, `p3_to_srgb_linear`, `bt2020_to_srgb_linear`, `CONTINUOUS_K`).
- **Partial opacity** on the element puts the slot in its own layer, hence `format` and `origin` varying. Rotation draws upright inside a turned layer. `.effect_applies_opacity(true)` opts a self-fading slot out of that layer and hands its opacity over as `site.opacity` to apply yourself; Benches doesn't set it, so `site.opacity` is always 1.0.
- `.effect_bleed(pt)` lets a slot paint past its rect. `.effect_backdrop(true)` requests a copy of the whole target; `.effect_backdrop_bounded(true)` (or `.effect_backdrop_rect([x, y, w, h])` in element points) copies only the slot's clipped rect plus bleed and narrows `site.scissor` to it, and `.effect_backdrop_coalesce(true)` lets adjacent disjoint bounded slots share one pass split. Benches uses none.
- `effect()` returns a normal `El`, so handlers, keys, sizing and children chain as usual.
- **Device changes and loss:** everything made on `f.device`, and any CPU state that indexes it (atlas placements, job ids), belongs in the struct rebuilt when `f.device_key()` changes. A lost device reaches the compositor as `release_gpu()`, called right after Rune drops the device, then a new key on a later frame. Benches keeps the default no-op `release_gpu` and rebuilds on the key, building pipelines inside `render`; `f.gpu_handle()` and `rune::prewarm_gpu_with` (macOS) would let a worker build them off the frame instead (see [references/api.md](references/api.md)); dropping early only matters on Windows D3D12, where a removed device's resources block making a new one; see [references/metal-backend.md](references/metal-backend.md).
- **Scroll-fade stops:** `f.prepare_ui()` hands the renderer the frame's `ScrollFade::stops` and effect-backdrop bounds, then uploads; `f.ui.prepare(..)` called directly leaves them as they were. Unlike `Frame::draw_ui`, neither syncs element shaders, layer masks or layer motion blur; Benches uses none.
- Benches' own `prepare` receives only `&State`. Cell metrics known only in the compositor must travel by message or interior mutability; Benches sends them to the session actor.

## References

| Task | Reference |
|---|---|
| `Compositor` trait methods, `Frame` fields, `EffectSite` fields | [references/api.md](references/api.md) |
| Native Metal backend limits, no wgpu fallback, the WGSL compiler, buffers, Benches' pipeline descriptor | [references/metal-backend.md](references/metal-backend.md) |

## File map (under `crates/`)

| Topic | Path |
|---|---|
| Trait, `Frame`, `GpuHandle`, worked example in docs | `rune/src/compose.rs` |
| `Frame::prepare_ui`, `draw_ui` | `rune/src/compose/paint.rs` |
| `EffectSite`, `EffectHook` | `rune-render/src/lib.rs`; `EffectSlot`'s fields in `rune-render/src/scaled.rs` |
| `draw_with`, `draw_over*`, `draw_with_backdrop*` | `rune-render/src/draw/frame.rs`; the app-facing `Renderer` wraps them in `rune/src/render/facade/` |
| `draw_with_effects`, scissor | `rune-render/src/draw.rs` |
| `Renderer::effect_sites` | `rune-render/src/pass.rs` |
| Isolated-layer formats | `rune-render/src/layers/policy.rs` |
| When partial frames run | `rune-render/src/damaged/retained.rs` (size caps), `rune-render/src/damaged/retained/policy.rs`; `whole` reasons in `rune/src/window/host/render.rs` |
| `prewarm_gpu_with` | `rune/src/render/warmup.rs`, `rune/src/render/prewarm.rs` |
| `Renderer::prepare`, `prepare_ui`, `prepare_lists` | `rune-render/src/upload.rs` |
| `Instance`, `Kind`, `KIND_*` | `rune-paint/src/instance.rs` |
| `El::effect*` | `rune/src/el/effect.rs`; `El::slant` in `rune/src/el/visuals/motion.rs`; bounded backdrop scissor and copies in `rune-render/src/effect_backdrop.rs` |
| Rune features (`metal-wgsl-compiler`, `wgpu-metal-fallback`, `gles`, `cpu-boot`) | `rune/Cargo.toml`, `rune-gpu/Cargo.toml` |
| WGSL compiler hook, missing-compiler error | `rune-gpu/src/metal/shader.rs`; registered by `App::compositor` in `rune/src/app/options.rs` |
| `Gpu::instance` without `wgpu-metal-fallback` | `rune/src/render/device.rs` (`wgpu_metal_fallback_disabled`), `rune/src/render/surface_setup.rs` (`apple_unavailable_backend_error`) |
| macOS pipeline cache (`Frame::pipeline_cache`) | `rune-render/src/pipelines/cache/disk.rs`, `rune-render/src/pipelines/vulkan_cache.rs` |
| `CLIP_WGSL` source | `rune-render/src/shaders/clip.wgsl` |
| `set_gpu_power_preference`, `set_gpu_memory_policy`, `set_gpu_limits`, `prewarm_gpu` | `rune/src/render/device/policy.rs`; adapter pick in `rune-gpu/src/pick.rs`, `rune-gpu/src/power.rs` |
| Colour helpers | `rune::color`, re-exporting `rune-core/src/color.rs` |
| Native Metal backend, backend choice and OS floor, `describe_gpu` | `rune-gpu/src/metal/`, `rune-gpu/src/backend.rs` |
| Metal command-buffer failure, lost callback | `rune-gpu/src/metal/submit/` (`failed` in `mod.rs`; `pop_completed`, `dispatch` in `retire.rs`), `rune-gpu/src/metal/device.rs` |
| `Gpu::is_lost`, window device replacement | `rune/src/render/gpu_loss/gpu.rs`, `rune/src/window/host/create/surface.rs` (`reattach`, `replace_lost_surface`) |
