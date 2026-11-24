use bytemuck::{Pod, Zeroable};
use lunaria_ffi::{FieldSpec, PackingRule, StructLayoutSchema, UniformPacking};
use lunaria_handles::FrameArena;
use lunaria_stdlib::bytes::{
    BytesError, as_bytes, cast_slice, cast_struct, cast_struct_copy, cast_struct_mut,
    slice_as_bytes,
};
use lunaria_stdlib::data::{
    ColdItem, DataBackend, DataError, Delta, MemoryDataBackend, Timeline, roll_cold_cluster,
};
use lunaria_stdlib::gfx::{
    MemoryVfs, RenderCommand, RenderCommandBuffer, ResourceLoader, ResourceState, ShaderCache,
    VfsBackend,
};
use lunaria_stdlib::math::{Mat4, Rect, Spring2D, Vec2, Vec3, Vec4};
use lunaria_stdlib::runtime::{
    Capabilities, Capability, HotReloadRuntime, MockModuleCompiler, RuntimeError,
};
use lunaria_stdlib::ui::{
    BentoGrid, Column, DrawerEdge, GravityCluster, LodLevel, LodThresholds, Portal, PortalMode,
    Row, SlotNode, match_lod,
};
use lunaria_vm::VmStatus;

#[test]
fn math_vectors_rect_mat4_and_spring() {
    let a = Vec2::new(3.0, 4.0);
    assert!((a.length() - 5.0).abs() < 1e-6);
    assert!((a.normalize().length() - 1.0).abs() < 1e-6);
    assert_eq!(Vec2::ZERO.lerp(Vec2::new(10.0, 20.0), 0.5), Vec2::new(5.0, 10.0));

    let x = Vec3::new(1.0, 0.0, 0.0);
    let y = Vec3::new(0.0, 1.0, 0.0);
    assert_eq!(x.cross(y), Vec3::new(0.0, 0.0, 1.0));
    assert_eq!(Vec4::new(1.0, 2.0, 3.0, 4.0).dot(Vec4::ONE), 10.0);

    let r1 = Rect::new(10.0, 20.0, 100.0, 50.0);
    assert_eq!(r1.center(), Vec2::new(60.0, 45.0));
    assert!(r1.contains(Vec2::new(50.0, 40.0)));
    assert!(!r1.contains(Vec2::new(200.0, 40.0)));
    let r2 = Rect::new(80.0, 40.0, 40.0, 40.0);
    assert!(r1.intersects(r2));
    assert_eq!(r1.union(r2), Rect::new(10.0, 20.0, 110.0, 60.0));
    assert_eq!(r1.inset(5.0), Rect::new(15.0, 25.0, 90.0, 40.0));

    let m = Mat4::translation(10.0, 20.0, 0.0) * Mat4::scale(2.0, 3.0, 1.0);
    assert_eq!(m.transform_point2(Vec2::new(4.0, 5.0)), Vec2::new(18.0, 35.0));
    assert_eq!(Mat4::IDENTITY.transpose(), Mat4::IDENTITY);

    let mut spring = Spring2D::new(Vec2::ZERO);
    spring.set_target(Vec2::new(100.0, -50.0));
    assert!(!spring.is_settled());
    for _ in 0..240 {
        spring.step(1.0 / 60.0);
    }
    assert!(spring.is_settled());
    assert_eq!(spring.position, Vec2::new(100.0, -50.0));
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
struct PacketHeader {
    magic: u32,
    version: u16,
    flags: u16,
}

#[test]
fn bytes_zero_copy_casting_and_validation() {
    let hdr = PacketHeader {
        magic: 0x4C55_4E41,
        version: 1,
        flags: 7,
    };
    let raw = as_bytes(&hdr);
    assert_eq!(raw.len(), 8);

    let parsed: &PacketHeader = cast_struct(raw).expect("aligned valid struct");
    assert_eq!(*parsed, hdr);

    // Size mismatch rejected
    assert_eq!(
        cast_struct::<PacketHeader>(&raw[..4]),
        Err(BytesError::SizeMismatch {
            expected: 8,
            actual: 4,
        })
    );

    // Unaligned buffer: cast_struct rejects, cast_struct_copy succeeds
    let mut padded = [0_u8; 16];
    padded[1..9].copy_from_slice(raw);
    assert!(matches!(
        cast_struct::<PacketHeader>(&padded[1..9]),
        Err(BytesError::AlignmentMismatch {
            required_align: 4
        })
    ));
    assert_eq!(cast_struct_copy::<PacketHeader>(&padded[1..9]), Ok(hdr));

    // Mutable cast
    let mut buf = [PacketHeader::zeroed()];
    let mut_bytes = bytemuck::bytes_of_mut(&mut buf[0]);
    let m: &mut PacketHeader = cast_struct_mut(mut_bytes).expect("aligned mut");
    m.magic = 42;
    assert_eq!(buf[0].magic, 42);

    // Slice cast
    let arr = [hdr, hdr];
    let slice_bytes = slice_as_bytes(&arr);
    let roundtrip: &[PacketHeader] = cast_slice(slice_bytes).expect("slice cast");
    assert_eq!(roundtrip, &arr);
    assert!(matches!(
        cast_slice::<PacketHeader>(&slice_bytes[..5]),
        Err(BytesError::InvalidSliceLength { .. })
    ));
}

#[test]
fn ui_declarative_builders_lod_and_taffy_layout() {
    let thresholds = LodThresholds::default();
    assert_eq!(match_lod(0.1, thresholds), LodLevel::Anchor);
    assert_eq!(match_lod(0.5, thresholds), LodLevel::Capsule);
    assert_eq!(match_lod(1.0, thresholds), LodLevel::Cluster);
    assert_eq!(match_lod(2.0, thresholds), LodLevel::Workbench);

    let tree = Column::build()
        .size(400.0, 300.0)
        .padding(10.0)
        .gap(8.0)
        .child(
            Row::build()
                .size(380.0, 40.0)
                .gap(10.0)
                .child(SlotNode::text("Header").size(100.0, 40.0))
                .child(SlotNode::text("Actions").size(80.0, 40.0)),
        )
        .child(BentoGrid::build(3, true).size(380.0, 120.0))
        .child(GravityCluster::build(1.2, 0.8).size(380.0, 80.0))
        .child(
            Portal::build(PortalMode::EdgeDrawer {
                edge: DrawerEdge::Right,
            })
            .size(120.0, 300.0),
        );

    let layout = tree.compute_layout(400.0, 300.0).expect("taffy layout");
    assert_eq!(layout.len(), 7);
    assert_eq!(layout.root().unwrap().rect, Rect::new(0.0, 0.0, 400.0, 300.0));
    // First Row starts at (10, 10) due to padding(10)
    assert_eq!(layout.nodes[1].rect, Rect::new(10.0, 10.0, 380.0, 40.0));
    // Second child inside Row starts at x = 100 + 10 (gap) = 110
    assert_eq!(layout.nodes[3].rect, Rect::new(110.0, 0.0, 80.0, 40.0));
}

#[test]
fn gfx_command_buffer_vfs_resource_loader_and_shader_cache() {
    let mut vfs = MemoryVfs::new();
    vfs.insert("textures/halo.png", b"PNGDATA".to_vec());
    assert!(vfs.exists("textures/halo.png"));
    assert_eq!(vfs.list("textures/"), vec!["textures/halo.png".to_owned()]);

    let mut loader = ResourceLoader::new(vfs);
    let rid_ok = loader.request("textures/halo.png");
    let rid_missing = loader.request("textures/missing.png");
    assert_eq!(loader.state(rid_ok), Some(&ResourceState::Pending));

    assert_eq!(loader.poll_all(), 2);
    assert_eq!(loader.state(rid_ok), Some(&ResourceState::Ready(b"PNGDATA".to_vec())));
    assert!(matches!(loader.state(rid_missing), Some(ResourceState::Failed(_))));
    assert!(loader.release(rid_ok));
    assert_eq!(loader.state(rid_ok), None);

    // ShaderCache deduplication by xxHash64 + UniformPacking validation
    let mut cache = ShaderCache::new();
    let mut packing = UniformPacking::new(PackingRule::Std140);
    packing.place("time", 1);
    packing.place("center", 2);
    let sksl = "uniform float time; uniform vec2 center; half4 main(float2 p) { return half4(1); }";
    let s1 = cache.compile_or_get(sksl, packing.clone());
    let s2 = cache.compile_or_get(sksl, packing);
    assert_eq!(s1, s2);
    assert_eq!(cache.len(), 1);

    let schema = StructLayoutSchema::build(
        "HaloUniforms",
        &[
            FieldSpec {
                name: "time".into(),
                size: 4,
                align: 4,
            },
            FieldSpec {
                name: "center".into(),
                size: 8,
                align: 8,
            },
        ],
    )
    .expect("valid schema");
    assert!(cache.validate_uniforms(s1, &schema));

    // RenderCommandBuffer batching & flush
    let mut rcb = RenderCommandBuffer::new();
    rcb.clear_screen(Vec4::new(0.0, 0.0, 0.0, 1.0));
    rcb.push_clip(Rect::new(0.0, 0.0, 800.0, 600.0));
    rcb.draw_rect(Rect::new(10.0, 10.0, 50.0, 50.0), Vec4::ONE, 8.0);
    rcb.draw_shader_pod(s1, Rect::new(0.0, 0.0, 100.0, 100.0), &Vec2::new(1.0, 2.0));
    rcb.pop_clip();
    assert_eq!(rcb.len(), 5);

    let mut flushed = Vec::new();
    rcb.flush(|cmds| flushed.extend_from_slice(cmds));
    assert_eq!(flushed.len(), 5);
    assert!(rcb.is_empty());
    assert!(matches!(flushed[3], RenderCommand::DrawShader { shader_id, .. } if shader_id == s1));
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
struct NodeRow {
    id: u64,
    x: f32,
    y: f32,
}

#[test]
fn data_backend_arena_cold_cluster_and_timeline() {
    let mut backend = MemoryDataBackend::new();
    let rows = [
        NodeRow {
            id: 1,
            x: 10.0,
            y: 20.0,
        },
        NodeRow {
            id: 2,
            x: 30.0,
            y: 40.0,
        },
    ];
    backend.insert_slice("nodes", &rows);

    let arena = FrameArena::with_capacity(4096);
    let queried: &[NodeRow] = backend.query_into_arena("nodes", &arena).expect("arena query");
    assert_eq!(queried, &rows);
    assert_eq!(
        backend.query_into_arena::<NodeRow>("missing", &arena),
        Err(DataError::NotFound("missing".into()))
    );

    // Deterministic roll_cold_cluster
    let items = vec![
        ColdItem {
            id: 1,
            age_days: 1.0,
            weight: 1.0,
        },
        ColdItem {
            id: 2,
            age_days: 90.0,
            weight: 2.0,
        },
        ColdItem {
            id: 3,
            age_days: 180.0,
            weight: 3.0,
        },
    ];
    let pick_a = roll_cold_cluster(&items, 12345, 30.0, 2);
    let pick_b = roll_cold_cluster(&items, 12345, 30.0, 2);
    assert_eq!(pick_a, pick_b);
    assert_eq!(pick_a.len(), 2);
    assert_ne!(pick_a[0], pick_a[1]);

    // Delta & Timeline undo/redo & time-travel
    let d = Delta::new(10, 20, "inc", 1);
    assert_eq!(d.invert().after, 10);

    let mut tl = Timeline::new(0_i32);
    tl.commit(10, "step1", 100);
    tl.commit(25, "step2", 200);
    assert_eq!(*tl.current(), 25);
    assert_eq!(tl.snapshot_at(0), Some(0));
    assert_eq!(tl.snapshot_at(1), Some(10));
    assert_eq!(tl.snapshot_at(2), Some(25));

    assert_eq!(tl.undo(), Some(&10));
    assert_eq!(tl.undo(), Some(&0));
    assert_eq!(tl.undo(), None);
    assert_eq!(tl.redo(), Some(&10));
    tl.commit(99, "branch", 300);
    assert!(!tl.can_redo());
    assert_eq!(*tl.current(), 99);
}

#[test]
fn runtime_hot_reload_and_diagnostics() {
    let mut rt = HotReloadRuntime::new(MockModuleCompiler);
    let caps = Capabilities {
        max_fuel: 1000,
        guards: vec![Capability::Sandbox, Capability::NoAlloc],
    };

    let info1 = rt.compile_module("lens_a", "return 42", caps.clone()).expect("v1 compile");
    assert_eq!(info1.generation, 1);
    let res1 = rt.execute("lens_a", 0).expect("v1 execute");
    assert_eq!(res1.status, VmStatus::Ok);
    assert_eq!(res1.r0, Some(42));

    // Hot reload replaces module and increments generation
    let info2 = rt.compile_module("lens_a", "return 77", caps.clone()).expect("v2 compile");
    assert_eq!(info2.generation, 2);
    let res2 = rt.execute("lens_a", 0).expect("v2 execute");
    assert_eq!(res2.r0, Some(77));

    // Compile error yields compact JSON diagnostic
    let err = rt.compile_module("bad", "ERROR here", caps).unwrap_err();
    match err {
        RuntimeError::Compile(ce) => {
            let json = ce.to_compact_json();
            assert!(json.contains("E0002"));
        }
        other => panic!("expected compile error, got {other:?}"),
    }

    assert!(rt.unload("lens_a"));
    assert_eq!(rt.generation("lens_a"), None);
}
