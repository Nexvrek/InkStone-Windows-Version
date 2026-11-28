use std::sync::Arc;

use inkstone_gpu::{
    BoundsQueryEntry, DabGpu, GpuContext, GpuOptions, PaintParamsGpu, RegionGpu, RenderSelection,
    RenderScene, RenderTile, SwapChainPresenter, TextureFormat, ThumbDrawQuad, ViewportParams,
    WarpParamsGpu, TILE_BYTES, TILE_SIDE,
};

#[test]
fn adapter_selection_and_shared_tiles() {
    let ctx = GpuContext::new().expect("GpuContext::new should succeed on D3D12");
    let info = ctx.info();
    println!("GPU Info: {}", info.to_json());
    assert!(!info.adapter_name.is_empty());
    assert!(info.dedicated_video_memory > 0);
    assert!(info.typed_uav_load_additional_formats);
    assert!(!info.using_pingpong_fallback);

    assert_eq!(ctx.read_pixel_rgba8(ctx.empty_tile(), 10, 10).unwrap(), [0, 0, 0, 0]);
    assert_eq!(ctx.read_pixel_rgba8(ctx.black_tile(), 10, 10).unwrap(), [0, 0, 0, 255]);
    assert_eq!(ctx.read_pixel_rgba8(ctx.paper_tile(), 10, 10).unwrap(), [255, 255, 255, 255]);
    assert_eq!(ctx.read_texture_bytes(ctx.full_mask()).unwrap(), vec![255]);
}

#[test]
fn smudge_prefilter_writes_only_the_active_extent() {
    let ctx = GpuContext::new().unwrap();
    let source = ctx.create_texture(24, 18, TextureFormat::Rgba16Float, false).unwrap();
    let reduced = ctx.create_texture(32, 32, TextureFormat::Rgba16Float, false).unwrap();
    let filtered = ctx.create_texture(32, 32, TextureFormat::Rgba16Float, false).unwrap();
    let mut batch = ctx.begin_batch();
    batch.fill_texture(&source, [1.0; 4]);
    batch.fill_texture(&reduced, [0.0; 4]);
    batch.fill_texture(&filtered, [0.0; 4]);
    batch.reduce_smudge_color(&source, &reduced, [24, 18, 8, 0]);
    batch.filter_smudge_color(&reduced, &filtered, [3, 3, 1, 0], vec![[0.0, 1.0]]);
    batch.submit_and_wait().unwrap();

    for texture in [&reduced, &filtered] {
        let pixels = ctx.read_texture_bytes(texture).unwrap();
        for (i, px) in pixels.chunks_exact(8).enumerate() {
            let component = if i % 32 < 3 && i / 32 < 3 { 0x3c00u16 } else { 0 };
            assert_eq!(px, &component.to_le_bytes().repeat(4));
        }
    }
}

#[test]
fn spectral_pigment_mix_yellow_blue_and_red_blue() {
    let ctx = GpuContext::new().unwrap();

    // 1. Yellow + Blue -> Green
    let orig = ctx.create_document_tile().unwrap();
    let dst = ctx.create_document_tile().unwrap();
    let cov = ctx.create_texture(TILE_SIDE, TILE_SIDE, TextureFormat::R16Float, false).unwrap();

    let mut batch = ctx.begin_batch();
    batch.fill_texture(&orig, [1.0, 1.0, 0.0, 1.0]);
    batch.copy_texture(&orig, &dst);
    batch.fill_texture(&cov, [0.0; 4]);
    let dab = DabGpu {
        shape: [128.0, 128.0, 32.0, 1.0],
        dynamics: [0.0, 1.0, 0.55, 1.0],
        grain_phase: 0,
        bristle_travel: 0.0,
        bristle_direction: 0.0,
        _pad: 0,
    };
    batch.paint(
        &dst,
        &orig,
        &cov,
        None,
        [0, 0, 255, 0],
        RegionGpu {
            area: [64, 64, 128, 128],
            origin: [0, 0, 0, 0],
        },
        PaintParamsGpu {
            color: [0.0, 0.0, 1.0, 1.0],
            controls: [1.0, 0.0, 1.0, 0.0],
            flags: [0, 1, 0, PaintParamsGpu::flags_bits(false, false, true, false)],
            grain: [0.0; 4],
        },
        vec![dab],
    );
    batch.submit_and_wait().unwrap();
    let px_green = ctx.read_pixel_rgba8(&dst, 128, 128).unwrap();
    println!("Yellow + Blue spectral mix = {:?}", px_green);
    assert!(px_green[1] > px_green[0] && px_green[1] > px_green[2], "Expected green dominance, got {:?}", px_green);

    // 2. Red + Blue -> Violet
    let mut batch2 = ctx.begin_batch();
    batch2.fill_texture(&orig, [1.0, 0.0, 0.0, 1.0]);
    batch2.copy_texture(&orig, &dst);
    batch2.fill_texture(&cov, [0.0; 4]);
    batch2.paint(
        &dst,
        &orig,
        &cov,
        None,
        [0, 0, 255, 0],
        RegionGpu {
            area: [64, 64, 128, 128],
            origin: [0, 0, 0, 0],
        },
        PaintParamsGpu {
            color: [0.0, 0.0, 1.0, 1.0],
            controls: [1.0, 0.0, 1.0, 0.0],
            flags: [0, 1, 0, PaintParamsGpu::flags_bits(false, false, true, false)],
            grain: [0.0; 4],
        },
        vec![dab],
    );
    batch2.submit_and_wait().unwrap();
    let px_violet = ctx.read_pixel_rgba8(&dst, 128, 128).unwrap();
    println!("Red + Blue spectral mix = {:?}", px_violet);
    assert!(px_violet[0] > px_violet[1] && px_violet[2] > px_violet[1], "Expected violet (red+blue > green), got {:?}", px_violet);
}

#[test]
fn all_brush_tips_and_pressure_opacity_ceiling() {
    let ctx = GpuContext::new().unwrap();
    let orig = ctx.create_document_tile().unwrap();
    let dst = ctx.create_document_tile().unwrap();
    let cov = ctx.create_texture(TILE_SIDE, TILE_SIDE, TextureFormat::R16Float, false).unwrap();

    for tip_shape in 0..=4u32 {
        let mut batch = ctx.begin_batch();
        batch.fill_texture(&orig, [0.0; 4]);
        batch.copy_texture(&orig, &dst);
        batch.fill_texture(&cov, [0.0; 4]);
        let dab = DabGpu {
            shape: [128.0, 128.0, 24.0, 0.4],
            dynamics: [0.3, 0.65, 0.9, 0.85],
            grain_phase: 0x12345678,
            bristle_travel: 1.2,
            bristle_direction: 0.3,
            _pad: 0,
        };
        batch.paint(
            &dst,
            &orig,
            &cov,
            None,
            [0, 0, 255, 0],
            RegionGpu {
                area: [80, 80, 96, 96],
                origin: [0, 0, 0, 0],
            },
            PaintParamsGpu {
                color: [0.2, 0.6, 0.9, 1.0],
                controls: [1.0, 0.0, 0.85, 0.0],
                flags: [tip_shape, 4, 0, PaintParamsGpu::flags_bits(false, false, false, true)],
                grain: [0.94, 1.0, 0.0, 0.0],
            },
            vec![dab; 4],
        );
        batch.submit_and_wait().unwrap();
        let center = ctx.read_pixel_rgba8(&dst, 128, 128).unwrap();
        assert!(center[3] > 20, "Tip shape {tip_shape} produced empty center");
        assert!(center[3] <= 105, "Pressure opacity ceiling violated for tip {tip_shape}: alpha={}", center[3]);
    }
}

#[test]
fn smudge_willow_masks_composite_and_transform_kernels() {
    let ctx = GpuContext::new().unwrap();

    // Willow + Layer masks
    let orig = ctx.create_document_tile().unwrap();
    let dst = ctx.create_document_tile().unwrap();
    let r8_mask = ctx.create_texture(TILE_SIDE, TILE_SIDE, TextureFormat::R8Unorm, false).unwrap();
    let mask_rgba = ctx.create_document_tile().unwrap();
    let masked_out = ctx.create_document_tile().unwrap();
    let inv_mask = ctx.create_document_tile().unwrap();
    let pasted_mask = ctx.create_document_tile().unwrap();

    let mut mask_bytes = vec![0u8; (TILE_SIDE * TILE_SIDE) as usize];
    for y in 20..80 {
        for x in 20..80 {
            mask_bytes[(y * TILE_SIDE + x) as usize] = 200;
        }
    }

    let mut b = ctx.begin_batch();
    b.fill_texture(&orig, [0.0; 4]);
    b.upload_texture(&r8_mask, mask_bytes, TILE_SIDE as usize);
    b.paint_willow(&dst, &orig, &r8_mask, [1.0, 0.2, 0.1, 1.0], 0);
    b.fill_texture(&mask_rgba, [0.5, 0.5, 0.5, 1.0]);
    b.apply_layer_mask(&masked_out, &dst, &mask_rgba);
    b.invert_layer_mask(&inv_mask, &mask_rgba);
    b.paste_layer_mask(&pasted_mask, &mask_rgba, &dst, None, [0, 0, 255, 0], [0, 0]);
    b.submit_and_wait().unwrap();

    let wp = ctx.read_pixel_rgba8(&dst, 40, 40).unwrap();
    assert!(wp[0] > 180 && wp[3] > 180);
    let mp = ctx.read_pixel_rgba8(&masked_out, 40, 40).unwrap();
    assert!(mp[3] > 80 && mp[3] < 130);
    let ip = ctx.read_pixel_rgba8(&inv_mask, 40, 40).unwrap();
    assert!((ip[0] as i32 - 127).abs() <= 2);

    // Smudge pipeline: load, reduce, filter, smudge, resolve
    let working = ctx.create_texture(TILE_SIDE, TILE_SIDE, TextureFormat::Rgba16Float, false).unwrap();
    let snapshot = ctx.create_texture(TILE_SIDE, TILE_SIDE, TextureFormat::Rgba16Float, false).unwrap();
    let reduced = ctx.create_texture(32, 32, TextureFormat::Rgba16Float, false).unwrap();
    let filtered = ctx.create_texture(32, 32, TextureFormat::Rgba16Float, false).unwrap();
    let resolved = ctx.create_document_tile().unwrap();

    let mut sb = ctx.begin_batch();
    sb.load_smudge_tile(&dst, &working);
    sb.copy_texture(&working, &snapshot);
    sb.reduce_smudge_color(&snapshot, &reduced, [TILE_SIDE, TILE_SIDE, 8, 0]);
    sb.filter_smudge_color(
        &reduced,
        &filtered,
        [32, 32, 2, 0],
        vec![[0.0, 0.6], [1.0, 0.2]],
    );
    sb.smudge(
        &working,
        &snapshot,
        None,
        &filtered,
        [0, 0, 255, 0],
        RegionGpu {
            area: [40, 40, 64, 64],
            origin: [0, 0, 0, 0],
        },
        PaintParamsGpu {
            color: [TILE_SIDE as f32, TILE_SIDE as f32, 32.0, 32.0],
            controls: [0.8, 0.1, 8.0, 0.5],
            flags: [0, 1, 0, PaintParamsGpu::flags_bits(false, false, true, false)],
            grain: [0.0; 4],
        },
        DabGpu {
            shape: [80.0, 80.0, 24.0, 1.0],
            dynamics: [0.0, 1.0, 0.85, 1.0],
            ..Default::default()
        },
    );
    sb.resolve_smudge_tile(
        &working,
        &dst,
        &resolved,
        None,
        [0, 0, 255, 0],
        RegionGpu {
            area: [0, 0, TILE_SIDE, TILE_SIDE],
            origin: [0, 0, 0, 0],
        },
        [0x1234, 1, 0, 0],
    );
    sb.submit_and_wait().unwrap();
    let smudged_edge = ctx.read_pixel_rgba8(&resolved, 82, 82).unwrap();
    assert!(smudged_edge[3] > 0, "Smudge should pull paint to (82, 82), got {:?}", smudged_edge);

    // Composite all 13 blend modes + bakeMergeBackdrop
    let comp_dst = ctx.create_document_tile().unwrap();
    let comp_src = ctx.create_document_tile().unwrap();
    let appearance = ctx.create_document_tile().unwrap();
    for mode in 0..=12u32 {
        let mut cb = ctx.begin_batch();
        cb.fill_texture(&comp_dst, [0.4, 0.5, 0.6, 0.8]);
        cb.fill_texture(&comp_src, [0.7, 0.3, 0.2, 0.5]);
        cb.composite(&comp_dst, &comp_src, 1.0, mode, mode % 2 == 1);
        cb.submit_and_wait().unwrap();
    }
    let mut mb = ctx.begin_batch();
    mb.fill_texture(&comp_dst, [0.5, 0.5, 0.5, 1.0]);
    mb.fill_texture(&comp_src, [0.4, 0.2, 0.1, 0.5]);
    mb.copy_texture(&comp_dst, &appearance);
    mb.composite(&appearance, &comp_src, 1.0, 1, false);
    mb.bake_merge_backdrop(&comp_src, &comp_dst, &appearance);
    mb.submit_and_wait().unwrap();

    // boundsK + lift + warp + editSelection + applyGradient
    let bounds_tile = ctx.create_document_tile().unwrap();
    let mut sparse = vec![0u8; TILE_BYTES];
    for y in 60..90usize {
        for x in 40..60usize {
            let idx = (y * TILE_SIDE as usize + x) * 4;
            sparse[idx] = 255;
            sparse[idx + 3] = 255;
        }
    }
    ctx.upload_texture(&bounds_tile, &sparse, (TILE_SIDE * 4) as usize).unwrap();
    let bounds = ctx
        .compute_bounds(
            &[BoundsQueryEntry {
                texture: bounds_tile.clone(),
                origin_x: 0,
                origin_y: 0,
                doc_width: 256,
                doc_height: 256,
                background: -1.0,
            }],
            None,
            [0, 0, 255, 0],
        )
        .unwrap();
    assert_eq!(bounds[0].0, [40, 60, 60, 90]);

    let lifted = ctx.create_texture(20, 30, TextureFormat::Rgba8Unorm, false).unwrap();
    let warped = ctx.create_document_tile().unwrap();
    let ramp = ctx.create_texture(256, 1, TextureFormat::Rgba32Float, false).unwrap();
    let mut ramp_data = Vec::with_capacity(256 * 16);
    for i in 0..256 {
        let t = i as f32 / 255.0;
        for f in [t, 1.0 - t, 0.5f32, 1.0f32] {
            ramp_data.extend_from_slice(&f.to_le_bytes());
        }
    }
    let mut tb = ctx.begin_batch();
    tb.fill_texture(&lifted, [0.0; 4]);
    tb.lift(
        &lifted,
        &bounds_tile,
        None,
        [0, 0, 255, 0],
        RegionGpu {
            area: [40, 60, 20, 30],
            origin: [0, 0, 40, 60],
        },
    );
    tb.warp(
        &warped,
        ctx.empty_tile(),
        &lifted,
        None,
        [0, 0, 255, 0],
        [0, 0, 256, 256],
        WarpParamsGpu {
            inv_x: [1.0, 0.0, -10.0, 0.0],
            inv_y: [0.0, 1.0, -10.0, 0.0],
            source: [40, 60, 60, 90],
            core: [40, 60, 60, 90],
            sample_origin_and_pass: [40, 60, 1, 0],
        },
    );
    tb.edit_selection(
        &warped,
        &warped,
        None,
        [0, 0, 255, 0],
        RegionGpu {
            area: [0, 0, 16, 16],
            origin: [0, 0, 0, 0],
        },
        [0.0, 1.0, 0.0, 1.0],
        1,
    );
    tb.upload_texture(&ramp, ramp_data, 256 * 16);
    tb.apply_gradient(
        &warped,
        &warped,
        None,
        &ramp,
        [0, 0, 255, 0],
        RegionGpu {
            area: [100, 100, 64, 64],
            origin: [0, 0, 0, 0],
        },
        [100.0, 100.0, 64.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
    );
    tb.submit_and_wait().unwrap();

    let warped_px = ctx.read_pixel_rgba8(&warped, 55, 75).unwrap();
    assert_eq!(warped_px, [255, 0, 0, 255]);
    let grad_px = ctx.read_pixel_rgba8(&warped, 150, 120).unwrap();
    assert!(grad_px[0] > 150 && grad_px[3] == 255);

    // Thumbnails + Scene Render
    let sums = ctx.create_texture(64, 64, TextureFormat::Rgba32Float, false).unwrap();
    let thumb_out = ctx.create_texture(64, 64, TextureFormat::Rgba8Unorm, false).unwrap();
    let mut thb = ctx.begin_batch();
    thb.thumbnail_ground(&sums, ctx.paper_tile());
    thb.thumbnail_tile(&sums, &warped, ctx.paper_tile(), [0, 0, 0, 0], [4.0, 4.0]);
    thb.thumbnail_resolve(&thumb_out, &sums);
    thb.submit_and_wait().unwrap();
    let thumb_bytes = ctx.read_texture_bytes(&thumb_out).unwrap();
    assert_eq!(thumb_bytes.len(), 64 * 64 * 4);

    let layer_thumb = ctx
        .render_layer_thumbnail(
            64,
            Some(([0.0, 0.0, 64.0, 64.0], ctx.paper_tile())),
            &[ThumbDrawQuad {
                doc_rect: [0.0, 0.0, 64.0, 64.0],
                uv_rect: [0.0, 0.0, 1.0, 1.0],
                texture: &warped,
            }],
        )
        .unwrap();
    assert_eq!(layer_thumb.len(), 64 * 64 * 4);

    let rendered = ctx
        .render_scene_to_rgba(
            512,
            512,
            None,
            &RenderScene {
                color_space: inkstone_gpu::SceneColorSpace::Srgb,
                doc_width: 256,
                doc_height: 256,
                viewport: ViewportParams {
                    offset_x: 64.0,
                    offset_y: 64.0,
                    zoom: 1.5,
                    rotation: 0.15,
                    dpi_scale_x: 1.0,
                    dpi_scale_y: 1.0,
                    matte_color: [0.18, 0.19, 0.21, 1.0],
                    ants_phase: 0.25,
                    flipped_h: false,
                    flipped_v: false,
                    dark_mode: true,
                },
                ground: ctx.paper_tile(),
                tiles: vec![RenderTile {
                    doc_rect: [0.0, 0.0, 256.0, 256.0],
                    uv_rect: [0.0, 0.0, 1.0, 1.0],
                    texture: &warped,
                }],
                selection: Some(RenderSelection {
                    bounds: [0.0, 0.0, 256.0, 256.0],
                    mapping: [0, 0, 255, 1],
                    canvas_size: [256, 256],
                    texture: &r8_mask,
                }),
            },
        )
        .unwrap();
    assert_eq!(rendered.len(), 512 * 512 * 4);
    assert!(rendered.chunks_exact(4).all(|px| px[3] == 255), "Backbuffer must stay opaque a=255");

    // Just above the rotated paper's top-left corner, the matte reaches the paper edge.
    let matte = &rendered[..4];
    for x in 64..80 {
        let offset = (63 * 512 + x) * 4;
        assert_eq!(&rendered[offset..offset + 4], matte, "matte at x={x}");
    }

    // Persistent Bgra8Unorm offscreen render target (pure GPU fence sync without readback)
    let persistent_bgra = ctx
        .create_texture(512, 512, TextureFormat::Bgra8Unorm, true)
        .unwrap();
    ctx.render_scene_to_texture(
        &persistent_bgra,
        None,
        &RenderScene {
            color_space: inkstone_gpu::SceneColorSpace::Srgb,
            doc_width: 256,
            doc_height: 256,
            viewport: ViewportParams {
                offset_x: 64.0,
                offset_y: 64.0,
                zoom: 1.5,
                rotation: 0.15,
                dpi_scale_x: 1.0,
                dpi_scale_y: 1.0,
                matte_color: [0.18, 0.19, 0.21, 1.0],
                ants_phase: 0.25,
                flipped_h: false,
                flipped_v: false,
                dark_mode: true,
            },
            ground: ctx.paper_tile(),
            tiles: vec![RenderTile {
                doc_rect: [0.0, 0.0, 256.0, 256.0],
                uv_rect: [0.0, 0.0, 1.0, 1.0],
                texture: &warped,
            }],
            selection: None,
        },
    )
    .unwrap();
}

#[test]
fn pingpong_fallback_matches_native_output() {
    let native = GpuContext::new().unwrap();
    let fallback = GpuContext::new_with_options(GpuOptions {
        force_pingpong: true,
        ..Default::default()
    })
    .unwrap();
    assert!(fallback.info().using_pingpong_fallback);

    let run = |ctx: &Arc<GpuContext>| -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
        let orig = ctx.create_document_tile().unwrap();
        let dst = ctx.create_document_tile().unwrap();
        let cov = ctx.create_texture(TILE_SIDE, TILE_SIDE, TextureFormat::R16Float, false).unwrap();
        let over = ctx.create_document_tile().unwrap();

        let mut b = ctx.begin_batch();
        b.fill_texture(&orig, [0.9, 0.8, 0.1, 1.0]);
        b.copy_texture(&orig, &dst);
        b.fill_texture(&cov, [0.0; 4]);
        let dab = DabGpu {
            shape: [128.0, 128.0, 30.0, 0.8],
            dynamics: [0.2, 0.8, 0.7, 0.8],
            ..Default::default()
        };
        b.paint(
            &dst,
            &orig,
            &cov,
            None,
            [0, 0, 255, 0],
            RegionGpu {
                area: [80, 80, 96, 96],
                origin: [0, 0, 0, 0],
            },
            PaintParamsGpu {
                color: [0.1, 0.2, 0.9, 1.0],
                controls: [0.9, 0.0, 0.8, 0.0],
                flags: [0, 1, 0, PaintParamsGpu::flags_bits(false, false, true, false)],
                grain: [0.0; 4],
            },
            vec![dab],
        );
        b.fill_texture(&over, [0.3, 0.6, 0.7, 0.5]);
        b.composite(&dst, &over, 0.8, 3, false);

        // Also test smudge + bakeMergeBackdrop + thumbnailTile ping-pong parity
        let sm_work = ctx.create_texture(TILE_SIDE, TILE_SIDE, TextureFormat::Rgba16Float, false).unwrap();
        let sm_snap = ctx.create_texture(TILE_SIDE, TILE_SIDE, TextureFormat::Rgba16Float, false).unwrap();
        let sm_resolved = ctx.create_document_tile().unwrap();
        b.load_smudge_tile(&dst, &sm_work);
        b.copy_texture(&sm_work, &sm_snap);
        b.smudge(
            &sm_work,
            &sm_snap,
            None,
            &sm_snap,
            [0, 0, 255, 0],
            RegionGpu {
                area: [80, 80, 96, 96],
                origin: [0, 0, 0, 0],
            },
            PaintParamsGpu {
                color: [TILE_SIDE as f32, TILE_SIDE as f32, TILE_SIDE as f32, TILE_SIDE as f32],
                controls: [0.75, 0.12, 8.0, 0.0],
                flags: [0, 1, 0, PaintParamsGpu::flags_bits(false, false, true, false)],
                grain: [0.0; 4],
            },
            DabGpu {
                shape: [128.0, 128.0, 24.0, 1.0],
                dynamics: [0.4, 1.0, 0.8, 1.0],
                ..Default::default()
            },
        );
        b.resolve_smudge_tile(
            &sm_work,
            &dst,
            &sm_resolved,
            None,
            [0, 0, 255, 0],
            RegionGpu {
                area: [0, 0, TILE_SIDE, TILE_SIDE],
                origin: [0, 0, 0, 0],
            },
            [0, 0, 0, 0],
        );

        let backdrop = ctx.create_document_tile().unwrap();
        let app = ctx.create_document_tile().unwrap();
        let layer = ctx.create_document_tile().unwrap();
        b.fill_texture(&backdrop, [0.4, 0.5, 0.6, 1.0]);
        b.fill_texture(&layer, [0.7, 0.2, 0.3, 0.6]);
        b.copy_texture(&backdrop, &app);
        b.composite(&app, &layer, 1.0, 1, false);
        b.bake_merge_backdrop(&layer, &backdrop, &app);

        let sums = ctx.create_texture(64, 64, TextureFormat::Rgba32Float, false).unwrap();
        let thumb_out = ctx.create_texture(64, 64, TextureFormat::Rgba8Unorm, false).unwrap();
        b.thumbnail_ground(&sums, ctx.paper_tile());
        b.thumbnail_tile(&sums, &dst, ctx.paper_tile(), [0, 0, 0, 0], [4.0, 4.0]);
        b.thumbnail_resolve(&thumb_out, &sums);

        b.submit_and_wait().unwrap();
        (
            ctx.read_texture_bytes(&dst).unwrap(),
            ctx.read_texture_bytes(&sm_resolved).unwrap(),
            ctx.read_texture_bytes(&layer).unwrap(),
            ctx.read_texture_bytes(&thumb_out).unwrap(),
        )
    };

    assert_eq!(run(&native), run(&fallback));
}

#[test]
fn batch_tile_readback_matches_individual() {
    let ctx = GpuContext::new().unwrap();

    // Empty input must not submit anything.
    assert!(ctx.read_tile_bytes_batch(&[]).unwrap().is_empty());

    // Mix solid fills with content that exercises non-zero row padding slots:
    // a horizontal gradient, a vertical gradient and a checkerboard.
    let mut tiles = Vec::with_capacity(40);
    let mut batch = ctx.begin_batch();
    for index in 0..40usize {
        let tile = ctx.create_document_tile().unwrap();
        match index % 4 {
            0 => batch.fill_texture(&tile, [index as f32 / 40.0, 0.25, 0.75, 1.0]),
            1 => {
                let mut px = Vec::with_capacity(TILE_BYTES);
                for _y in 0..TILE_SIDE {
                    for x in 0..TILE_SIDE {
                        px.extend_from_slice(&[
                            (x as u8).wrapping_add(index as u8),
                            (index as u8).wrapping_mul(3),
                            0x40,
                            0xff,
                        ]);
                    }
                }
                batch.upload_texture(&tile, px, TILE_SIDE as usize * 4);
            }
            2 => {
                let mut px = Vec::with_capacity(TILE_BYTES);
                for y in 0..TILE_SIDE {
                    for x in 0..TILE_SIDE {
                        px.extend_from_slice(&[
                            (y as u8).wrapping_mul(5),
                            (x as u8) ^ (y as u8),
                            index as u8,
                            0xff,
                        ]);
                    }
                }
                batch.upload_texture(&tile, px, TILE_SIDE as usize * 4);
            }
            _ => {
                let mut px = Vec::with_capacity(TILE_BYTES);
                for y in 0..TILE_SIDE {
                    for x in 0..TILE_SIDE {
                        let on = ((x / 8) + (y / 8)) % 2 == 0;
                        px.extend_from_slice(if on { &[0xa0, 0xb0, 0xc0, 0xff] } else { &[0x10, 0x20, 0x30, 0xff] });
                    }
                }
                batch.upload_texture(&tile, px, TILE_SIDE as usize * 4);
            }
        }
        tiles.push(tile);
    }
    batch.submit_and_wait().unwrap();

    // Batches of 0, 1, 7 and 40 cover the empty, single and cross-batch cases.
    for count in [0usize, 1, 7, 40] {
        let subset = &tiles[..count];
        let batched = ctx.read_tile_bytes_batch(subset).unwrap();
        assert_eq!(batched.len(), count);
        for (index, tile) in subset.iter().enumerate() {
            let single = ctx.read_texture_bytes(tile).unwrap();
            assert_eq!(batched[index].len(), single.len(), "tile {index} length");
            assert_eq!(batched[index], single, "tile {index} contents");
        }
    }
}

#[test]
fn tile_pool_and_presenter_null_safety() {
    let ctx = GpuContext::new().unwrap();
    for _ in 0..64 {
        let _t = ctx.create_document_tile().unwrap();
    }
    ctx.trim_pools();
    let res = unsafe {
        SwapChainPresenter::attach_panel(ctx.clone(), std::ptr::null_mut(), 800, 600, 1.0, 1.0)
    };
    assert!(res.is_err());

    // Regression test for re-entrant lifecycle lock: submit async batch with ephemeral
    // textures dropped immediately on CPU before fence completes, then reclaim via sync/next batch.
    for _ in 0..8 {
        let ephemeral = ctx.create_document_tile().unwrap();
        let mut b = ctx.begin_batch();
        b.fill_texture(&ephemeral, [0.25, 0.5, 0.75, 1.0]);
        let _fence = b.submit().unwrap();
        drop(ephemeral);
    }
    ctx.sync().unwrap();
}
