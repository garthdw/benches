---
name: rune-compositor
description: Rune's custom GPU drawing contract as used by Benches - Compositor, Frame, effect slots, EffectSite, sRGB handling, device changes, cache trims, `rune::wgpu` and the native Metal backend. Use when changing render.rs or cell.wgsl, or adding GPU-drawn surfaces, instead of reading the Rune source.
---

# Rune compositor and effect slots

Verified against Rune rev `8c90428` (the pin in `Cargo.toml`). Rune no longer uses wgpu, wgpu-hal, naga or winit: its `rune-gpu` crate is a wgpu-shaped API of its own over Metal, DX12 and Vulkan, which Benches names as `rune::wgpu` (no crates.io `wgpu` dependency, no `[patch.crates-io]`), and runtime WGSL goes through Rune's `rune-wgsl`. Benches builds Rune with `default-features = false` plus `metal-backend`, `metal-wgsl-compiler`, `partial-damage` (without it `partial_frames` hits stubs and every frame draws whole), `layer-effects` (offscreen isolated layers; implies `uber-shaders`, without which `CLIP_WGSL` is empty) and `retained-paint`. No `cpu-boot`; `gles`, `metal-ray-query` and `wgpu-metal-fallback` are now no-op aliases. If the pin or features have moved, check anything you rely on.

Source, when this isn't enough: `~/.cargo/git/checkouts/rune-c9b805e9ed8a3730/8c90428/crates`. Use the file map at the end.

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
- **Slant:** `El::slant(radians)` on the effect element leans the slot; the hook only gets the tangent as `site.slant` (scissor stays the upright rect) and must cut its own parallelogram, e.g. with `sd_slanted` from `rune::render::CLIP_WGSL` prepended to its WGSL. Benches never slants the terminal slot and doesn't prepend `CLIP_WGSL`; if it ever does, cell.wgsl's names (`vs`, `fs`, `fs_image`, `srgb_decode`, `MODE_*`) don't clash with CLIP's (`sd_continuous`, `sd_rounded`, `sd_slanted`, `ramp`, `ramp_stops`, `unpack_clip_radii`, `unpack_f16`, `unpack_f16x2`, `clip_alpha`, `clip_alpha_stops`, `hole_alpha`, `wrap_texel`, `srgb_encode`, `p3_to_srgb_linear`, `bt2020_to_srgb_linear`, `dither_*`, `CONTINUOUS_K`).
- **Partial opacity** on the element puts the slot in its own layer, hence `format` and `origin` varying. Rotation draws upright inside a turned layer. `.effect_applies_opacity(true)` opts a self-fading slot out of that layer and hands its opacity over as `site.opacity` to apply yourself; Benches doesn't set it, so `site.opacity` is always 1.0.
- `.effect_bleed(pt)` lets a slot paint past its rect. `.effect_backdrop(true)` requests a copy of the whole target; `.effect_backdrop_bounded(true)` (or `.effect_backdrop_rect([x, y, w, h])` in element points) copies only the slot's clipped rect plus bleed and narrows `site.scissor` to it, and `.effect_backdrop_coalesce(true)` lets adjacent disjoint bounded slots share one pass split. Benches uses none.
- `effect()` returns a normal `El`, so handlers, keys, sizing and children chain as usual.
- **Device changes and loss:** everything made on `f.device`, and any CPU state that indexes it (atlas placements, job ids), belongs in the struct rebuilt when `f.device_key()` changes. A lost device, or one released for a minimised window (`release_gpu_when_minimized`, which Benches sets to 30 s), reaches the compositor as `release_gpu()`, called before Rune checks whether the device can go, then a new key on a later frame. Benches' `release_gpu` drops its whole `Gpu`, as anything left would keep the device alive, and `render` rebuilds it on the key. The main window's first pipelines come from `TerminalCompositor::prewarmed`, which builds them in `rune::prewarm_gpu_with` (macOS; elsewhere the callback is dropped). Rune can discard a prewarm and keep its callback without ever running it, so `take_prewarmed` waits only once the callback has reported this frame's key. Every other rebuild happens inside `render`, about 1.5 ms once macOS has cached the shader and 150 ms or more before (see [references/api.md](references/api.md) for `f.gpu_handle()`); dropping early only matters on Windows D3D12, where a removed device's resources block making a new one; see [references/metal-backend.md](references/metal-backend.md).
- **Memory trims:** `trim_caches(CacheTrim)` is Rune asking the compositor, outside any frame, to drop cold GPU caches on its periodic active trim, at idle or hidden rest, and on OS memory warnings. Benches keeps everything through `Active` and idle `Rest { all: false }` (2 s idle; dropping the atlases there would raster every glyph again on the next keystroke), and drops its whole `Gpu` (atlases, image textures, slot buffers) on `Rest { all: true }` and any `MemoryWarning`; the next `render` rebuilds it, as after a device change. `ImageTextures::sweep` runs only inside `render`.
- **No stall redraw:** on macOS Rune can keep motion moving from another thread while the UI thread is blocked, but never in a window with a custom `Compositor` (`StallGate` in `rune-host/src/window/host/stall_present/mod.rs`), so a blocked UI thread freezes Benches' terminal windows whole.
- **`rune::wgpu` is per platform:** it re-exports `rune-gpu`'s Metal types on macOS and its Vulkan types on Linux, separate implementations with the same wgpu-shaped surface. render.rs compiling on macOS doesn't prove it compiles on Linux; build both.
- **WGSL compiler:** `App::compositor` installs the `rune-wgsl` hook (`rune::wgpu::register_wgsl_compiler()`), and `create_shader_module` parses non-built-in WGSL right away. Code that makes `cell.wgsl`'s module on a device it got another way (`rune::render::Gpu::headless()` in a unit test) must call `rune::wgpu::register_wgsl_compiler()` first, or the module reports a validation error, which panics on a headless device. The hook is process-wide, so such a test can pass only because another test in the binary installed it first.
- **Scroll-fade stops:** Rune syncs the frame's effect slices (element shaders, layer masks, motion blur, shadows, backdrop filters) into `f.ui` before calling `render`. `f.prepare_ui()` then hands it the frame's `ScrollFade::stops`, dither setting, effect-backdrop bounds and spatial nodes, and uploads; `f.ui.prepare(..)` called directly leaves those as they were. Benches uses none of them, but dithering is on by default: on 8-bit targets it adds a little noise to Rune's own gradients, soft shadows and blurred layers, not to what the terminal slot draws.
- Benches' own `prepare` receives the state only shared, as `&impl TerminalSource`. Cell metrics known only in the compositor must travel by message or interior mutability; Benches passes them to `TerminalSource::resize`.

## References

| Task | Reference |
|---|---|
| `Compositor` trait methods, `CacheTrim`, `Frame` fields, `EffectSite` fields | [references/api.md](references/api.md) |
| Native Metal backend limits, no wgpu fallback, the WGSL compiler, buffers, Benches' pipeline descriptor | [references/metal-backend.md](references/metal-backend.md) |

## File map (under `crates/`)

`rune/src/compose.rs` only re-exports `rune_host::compose`.

| Topic | Path |
|---|---|
| Trait, `CacheTrim`, `Frame`, worked example in docs | `rune-host/src/compose.rs`; `GpuHandle` in `rune-host/src/compose/gpu_handle.rs` |
| `Frame::prepare_ui`, `draw_ui` | `rune-host/src/compose/paint.rs`; effect slices synced before `render` in `rune-host/src/frame/compositor.rs` |
| `trim_caches` callers | `rune-host/src/window/host/app.rs` (`trim_unused_app_with_drop`, `give_back_app_with_drop`, `memory_warning_app_with_drop`) |
| `EffectSite`, `EffectHook` | `rune-render-core/src/lib.rs`; `EffectSlot`'s fields in `rune-render-core/src/scaled.rs` |
| `draw_with`, `draw_over*`, `draw_with_backdrop*` | `rune-render-core/src/draw/frame.rs`; the app-facing `Renderer` derefs to `RendererCore` (`rune-host/src/render.rs`, constructors in `rune-host/src/render/facade.rs`) |
| `draw_with_effects`, scissor | `rune-render-core/src/draw/plain.rs`; `slot_scissor` in `rune-paint/src/backdrop_math.rs` |
| `Renderer::effect_sites` | `rune-render-core/src/pass.rs` |
| Isolated-layer formats | `rune-render-core/src/layers_core/policy.rs` |
| When partial frames run | `rune-render-core/src/damaged/retained.rs`, `retained/policy.rs` (size caps, timings), `retained/cadence.rs` (unfocused 4 Hz); integrated-GPU area cap in `rune-host/src/window/surface/damage/plan/sustained.rs`; `whole` reasons in `rune-host/src/window/host/render/prepare.rs` and `prepare/unfocused.rs` |
| `prewarm_gpu_with` | `rune-host/src/render/warmup.rs`, `rune-host/src/render/prewarm.rs` |
| `Renderer::prepare`, `prepare_ui`, `prepare_lists` | `rune-render-core/src/upload.rs` |
| `Instance`, `Kind`, `KIND_*` | `rune-paint/src/instance.rs` |
| `El::effect*` | `rune-el/src/el/effect.rs`; `El::slant` in `rune-el/src/el/visuals/motion.rs`; bounded backdrop copies in `rune-render-fx/src/effect_backdrop.rs` |
| Rune features (`partial-damage`, `layer-effects`, `uber-shaders`, `metal-wgsl-compiler`, `cpu-boot`, the no-op aliases) | `rune/Cargo.toml`, `rune-gpu/Cargo.toml` |
| `rune::wgpu`, per-platform type exports | `rune/src/lib.rs` (`pub mod wgpu`); `rune-gpu/src/lib.rs` (`pub use metal::exports::*` and the Vulkan, DX12 equivalents) |
| Uncaptured GPU errors | `rune-gpu/src/error_hub.rs` (`ErrorHub::report`), Rune's handlers in `rune-host/src/render/gpu_loss/report.rs` |
| Metal descriptor, binding and pass validation | `rune-gpu/src/bind_check.rs`, `rune-gpu/src/render_pass_check.rs`, `rune-gpu/src/metal/resource_check.rs`, `rune-gpu/src/metal/pipeline_check.rs` |
| WGSL compiler hook, missing-compiler error | `rune-render-core/src/lib.rs` (`register_wgsl_compiler`), `rune-gpu/src/wgsl_hooks.rs`, `rune-gpu/src/metal/shader.rs`; called by `App::compositor` in `rune-host/src/app/options.rs`; the compiler is `rune-wgsl`, glued by `rune-wgsl-gpu` |
| `Gpu::instance` on Apple | `rune-host/src/render/device.rs` (`wgpu_metal_fallback_disabled`), `rune-host/src/render/surface_setup.rs` (`apple_unavailable_backend_error`) |
| macOS pipeline cache (`Frame::pipeline_cache`) | `rune-render-core/src/pipelines/cache/disk.rs`, `rune-render-core/src/pipelines/vulkan_cache.rs` |
| `CLIP_WGSL` source | `rune-render-core/src/shaders/clip.wgsl`, joined in `rune-render-core/src/uber_wgsl.rs` |
| `set_gpu_power_preference`, `set_gpu_memory_policy`, `set_gpu_limits`, `prewarm_gpu`, `App::retain_large_damage` | `rune-host/src/render/device/policy.rs`, `rune-host/src/app/options.rs`; adapter pick in `rune-gpu/src/pick.rs`, `rune-gpu/src/power.rs` |
| Colour helpers | `rune::color`, re-exporting `rune-core/src/color.rs` (`srgb_decode` from `rune-motion/src/value.rs`) |
| Native Metal backend, backend choice and OS floor, `describe_gpu` | `rune-gpu/src/metal/`, `rune-gpu/src/backend.rs`, `rune-gpu/src/features.rs` |
| Metal command-buffer failure, lost callback | `rune-gpu/src/metal/submit/` (`failed` in `mod.rs`; `pop_completed`, `dispatch` in `retire.rs`), `rune-gpu/src/metal/device.rs` |
| `Gpu::is_lost`, window device replacement, loss limits | `rune-host/src/render/gpu_loss/gpu.rs`, `rune-host/src/window/host/create/surface.rs` (`reattach`, `replace_lost_surface`), `rune-gpu/src/fallback.rs` |
