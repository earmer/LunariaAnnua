use bytemuck::{Pod, Zeroable};
use lunaria_ffi::{FieldSpec, PackingRule, StructLayoutSchema, UniformPacking};
use lunaria_handles::FrameArena;
use lunaria_stdlib::{bytes::*, data::*, gfx::*, math::*, runtime::*, ui::*};
use lunaria_vm::VmStatus;

macro_rules! check_eq {
    ($($a:expr => $b:expr),* $(,)?) => { $(assert_eq!($a, $b);)* };
}

#[test]
fn math_vectors_rect_mat4_and_spring() {
    let a = Vec2::new(3.0, 4.0);
    assert!((a.length() - 5.0).abs() < 1e-6 && (a.normalize().length() - 1.0).abs() < 1e-6);
    let (r1, r2) = (Rect::new(10.0, 20.0, 100.0, 50.0), Rect::new(80.0, 40.0, 40.0, 40.0));
    let m = Mat4::translation(10.0, 20.0, 0.0) * Mat4::scale(2.0, 3.0, 1.0);
    check_eq!(
        Vec2::ZERO.lerp(Vec2::new(10.0, 20.0), 0.5) => Vec2::new(5.0, 10.0),
        Vec3::new(1.0, 0.0, 0.0).cross(Vec3::new(0.0, 1.0, 0.0)) => Vec3::new(0.0, 0.0, 1.0),
        Vec4::new(1.0, 2.0, 3.0, 4.0).dot(Vec4::ONE) => 10.0,
        r1.center() => Vec2::new(60.0, 45.0),
        r1.union(r2) => Rect::new(10.0, 20.0, 110.0, 60.0),
        r1.inset(5.0) => Rect::new(15.0, 25.0, 90.0, 40.0),
        m.transform_point2(Vec2::new(4.0, 5.0)) => Vec2::new(18.0, 35.0),
        Mat4::IDENTITY.transpose() => Mat4::IDENTITY,
    );
    assert!(
        r1.contains(Vec2::new(50.0, 40.0))
            && !r1.contains(Vec2::new(200.0, 40.0))
            && r1.intersects(r2)
    );

    let mut spring = Spring2D::new(Vec2::ZERO);
    spring.set_target(Vec2::new(100.0, -50.0));
    assert!(!spring.is_settled());
    for _ in 0..240 {
        spring.step(1.0 / 60.0);
    }
    assert!(spring.is_settled() && spring.position == Vec2::new(100.0, -50.0));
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
    let mut padded = [0_u8; 16];
    padded[1..9].copy_from_slice(raw);
    let mut buf = [PacketHeader::zeroed()];
    cast_struct_mut::<PacketHeader>(bytemuck::bytes_of_mut(&mut buf[0])).unwrap().magic = 42;
    let arr = [hdr, hdr];
    let slice_bytes = slice_as_bytes(&arr);
    check_eq!(
        (raw.len(), cast_struct::<PacketHeader>(raw)) => (8, Ok(&hdr)),
        cast_struct::<PacketHeader>(&raw[..4]) => Err(BytesError::SizeMismatch { expected: 8, actual: 4 }),
        cast_struct::<PacketHeader>(&padded[1..9]) => Err(BytesError::AlignmentMismatch { required_align: 4 }),
        cast_struct_copy::<PacketHeader>(&padded[1..9]) => Ok(hdr),
        buf[0].magic => 42,
        cast_slice::<PacketHeader>(slice_bytes) => Ok(arr.as_slice()),
    );
    assert!(matches!(
        cast_slice::<PacketHeader>(&slice_bytes[..5]),
        Err(BytesError::InvalidSliceLength { .. })
    ));
}

#[test]
fn ui_declarative_builders_lod_and_taffy_layout() {
    let t = LodThresholds::default();
    for (z, lvl) in [
        (0.1, LodLevel::Anchor),
        (0.5, LodLevel::Capsule),
        (1.0, LodLevel::Cluster),
        (2.0, LodLevel::Workbench),
    ] {
        assert_eq!(match_lod(z, t), lvl);
    }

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
    check_eq!(
        layout.len() => 7,
        layout.root().unwrap().rect => Rect::new(0.0, 0.0, 400.0, 300.0),
        layout.nodes[1].rect => Rect::new(10.0, 10.0, 380.0, 40.0),
        layout.nodes[3].rect => Rect::new(110.0, 0.0, 80.0, 40.0),
    );
}

#[test]
fn gfx_command_buffer_vfs_resource_loader_and_shader_cache() {
    let mut vfs = MemoryVfs::new();
    vfs.insert("textures/halo.png", b"PNGDATA".to_vec());
    assert!(vfs.exists("textures/halo.png") && vfs.list("textures/") == ["textures/halo.png"]);

    let mut loader = ResourceLoader::new(vfs);
    let (rid_ok, rid_missing) =
        (loader.request("textures/halo.png"), loader.request("textures/missing.png"));
    check_eq!(
        loader.state(rid_ok) => Some(&ResourceState::Pending),
        loader.poll_all() => 2,
        loader.state(rid_ok) => Some(&ResourceState::Ready(b"PNGDATA".to_vec())),
    );
    assert!(matches!(loader.state(rid_missing), Some(ResourceState::Failed(_))));
    assert!(loader.release(rid_ok) && loader.state(rid_ok).is_none());

    let mut cache = ShaderCache::new();
    let mut packing = UniformPacking::new(PackingRule::Std140);
    packing.place("time", 1);
    packing.place("center", 2);
    let sksl = "uniform float time; uniform vec2 center; half4 main(float2 p) { return half4(1); }";
    let s1 = cache.compile_or_get(sksl, packing.clone());
    assert_eq!((s1, cache.len()), (cache.compile_or_get(sksl, packing), 1));
    let spec = |n: &str, size, align| FieldSpec {
        name: n.into(),
        size,
        align,
    };
    let schema =
        StructLayoutSchema::build("HaloUniforms", &[spec("time", 4, 4), spec("center", 8, 8)])
            .unwrap();
    assert!(cache.validate_uniforms(s1, &schema));

    let mut rcb = RenderCommandBuffer::new();
    rcb.clear_screen(Vec4::new(0.0, 0.0, 0.0, 1.0));
    rcb.push_clip(Rect::new(0.0, 0.0, 800.0, 600.0));
    rcb.draw_rect(Rect::new(10.0, 10.0, 50.0, 50.0), Vec4::ONE, 8.0);
    rcb.draw_shader_pod(s1, Rect::new(0.0, 0.0, 100.0, 100.0), &Vec2::new(1.0, 2.0));
    rcb.pop_clip();
    assert_eq!(rcb.len(), 5);

    let mut flushed = Vec::new();
    rcb.flush(|cmds| flushed.extend_from_slice(cmds));
    assert!(flushed.len() == 5 && rcb.is_empty());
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
    let item = |id, age_days, weight| ColdItem {
        id,
        age_days,
        weight,
    };
    let items = [item(1, 1.0, 1.0), item(2, 90.0, 2.0), item(3, 180.0, 3.0)];
    let (pick_a, pick_b) =
        (roll_cold_cluster(&items, 12345, 30.0, 2), roll_cold_cluster(&items, 12345, 30.0, 2));
    assert!(pick_a == pick_b && pick_a.len() == 2 && pick_a[0] != pick_a[1]);

    let mut tl = Timeline::new(0_i32);
    tl.commit(10, "step1", 100);
    tl.commit(25, "step2", 200);
    check_eq!(
        backend.query_into_arena::<NodeRow>("nodes", &arena) => Ok(rows.as_slice()),
        backend.query_into_arena::<NodeRow>("missing", &arena) => Err(DataError::NotFound("missing".into())),
        Delta::new(10, 20, "inc", 1).invert().after => 10,
        (*tl.current(), tl.snapshot_at(0), tl.snapshot_at(1), tl.snapshot_at(2)) => (25, Some(0), Some(10), Some(25)),
    );
    assert_eq!(tl.undo(), Some(&10));
    assert_eq!(tl.undo(), Some(&0));
    assert_eq!(tl.undo(), None);
    assert_eq!(tl.redo(), Some(&10));
    tl.commit(99, "branch", 300);
    assert!(!tl.can_redo() && *tl.current() == 99);
}

#[test]
fn runtime_hot_reload_and_diagnostics() {
    let mut rt = HotReloadRuntime::new(MockModuleCompiler);
    let caps = Capabilities {
        max_fuel: 1000,
        max_heap_bytes: 16 * 1024 * 1024,
        guards: vec![Capability::NoAlloc],
    };
    let info1 = rt.compile_module("lens_a", "return 42", caps.clone()).expect("v1 compile");
    let res1 = rt.execute("lens_a", 0).expect("v1 execute");
    let info2 = rt.compile_module("lens_a", "return 77", caps.clone()).expect("v2 compile");
    check_eq!(
        (info1.generation, res1.status, res1.r0) => (1, VmStatus::Ok, Some(42)),
        (info2.generation, rt.execute("lens_a", 0).unwrap().r0) => (2, Some(77)),
    );
    match rt.compile_module("bad", "ERROR here", caps).unwrap_err() {
        RuntimeError::Compile(ce) => assert!(ce.to_compact_json().contains("E0002")),
        other => panic!("expected compile error, got {other:?}"),
    }
    assert!(rt.unload("lens_a") && rt.generation("lens_a").is_none());
}

#[test]
fn stdlib_host_math_io_and_hot_reload_execution() {
    use lunaria_stdlib::register_stdlib_with_writer;
    use lunaria_vm::{HostRegistry, Instruction, Module, Opcode, Vm};
    use std::sync::{Arc, Mutex};

    let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let mut reg = HostRegistry::new();
    register_stdlib_with_writer(&mut reg, buf.clone());

    let module = Module::new(
        vec![],
        vec![9.0_f64.to_bits(), 2.0_f64.to_bits(), 3.0_f64.to_bits()],
        vec![
            Instruction::ad(Opcode::LoadConst, 0, 0),
            Instruction::ad(Opcode::CallHost, 0, 0), // r0 = sqrt(9.0) = 3.0
            Instruction::ad(Opcode::LoadConst, 1, 1),
            Instruction::ad(Opcode::LoadConst, 2, 2),
            Instruction::ad(Opcode::CallHost, 1, 1), // r1 = pow(2.0, 3.0) = 8.0
            Instruction::abc(Opcode::AddF64, 0, 0, 1),
            Instruction::ad_signed(Opcode::LoadImm, 3, 42),
            Instruction::ad(Opcode::CallHost, 3, 2), // __println_i64(42)
            Instruction::abc(Opcode::Halt, 0, 0, 0),
        ],
    )
    .with_host_imports(vec![
        "std.math.sqrt".to_owned(),
        "std.math.pow".to_owned(),
        "std.io.__println_i64".to_owned(),
    ]);

    let mut vm = Vm::new(&module);
    vm.bind_hosts(&reg).expect("bind stdlib");
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert!((f64::from_bits(vm.reg(0).unwrap()) - 11.0).abs() < 1e-12);
    assert_eq!(String::from_utf8(buf.lock().unwrap().clone()).unwrap(), "42\n");

    let mut rt = HotReloadRuntime::with_stdlib(MockModuleCompiler);
    rt.register_host_fn("custom.ping", |call| call.ret_i64(7));
    rt.compile_module("m", "return 9", Capabilities::default()).expect("compile");
    let res = rt.execute("m", 0).expect("execute");
    assert_eq!((res.status, res.r0), (VmStatus::Ok, Some(9)));
}
