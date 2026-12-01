use bytemuck::{Pod, Zeroable};
use lunaria_ffi::c_abi::*;
use lunaria_ffi::{
    DisplayMode, FieldSpec, FlexDirection, LayoutError, LunariaLayoutRect, LunariaUiStyle,
    PackingRule, SchemaError, StructLayoutSchema, UniformPacking, compute_ui_layout,
    place_uniform_slot,
};
use std::ptr::{null, null_mut};

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
struct PaddedItem {
    flag: u8,
    _pad0: [u8; 3],
    val: f32,
}

fn build_schema(name: &str, specs: &[(&str, usize, usize)]) -> StructLayoutSchema {
    let fields: Vec<_> = specs.iter().map(|&(n, s, a)| FieldSpec::new(n, s, a)).collect();
    StructLayoutSchema::build(name, &fields).expect("valid schema")
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> LunariaLayoutRect {
    LunariaLayoutRect {
        x,
        y,
        width,
        height,
    }
}

fn sized(width: f32, height: f32) -> LunariaUiStyle {
    LunariaUiStyle {
        size: [width, height],
        ..LunariaUiStyle::default()
    }
}

unsafe fn alloc_pod<T>(arena: *mut LunariaArena, count: usize) -> *mut T {
    let (sz, al) = (core::mem::size_of::<T>(), core::mem::align_of::<T>());
    // SAFETY: Caller guarantees `arena` is valid.
    unsafe { lunaria_alloc_slice(arena, sz, al, count).cast::<T>() }
}

#[test]
fn schema_inserts_internal_and_trailing_padding() {
    for (name, specs, pad_offset) in [
        ("PaddedItem", &[("flag", 1, 1), ("val", 4, 4)][..], 1),
        ("Trailing", &[("a", 4, 4), ("b", 1, 1)][..], 5),
    ] {
        let schema = build_schema(name, specs);
        assert_eq!((schema.size, schema.align, schema.fields.len()), (8, 4, 3));
        assert!(schema.has_zero_implicit_padding());
        assert_eq!(schema.padding_fields().count(), 1);
        let pad = schema.padding_fields().next().expect("pad");
        assert_eq!((pad.name.as_str(), pad.offset, pad.size), ("_pad0", pad_offset, 3));
    }
    let padded = build_schema("PaddedItem", &[("flag", 1, 1), ("val", 4, 4)]);
    assert!(padded.matches_pod_type::<PaddedItem>());
}

#[test]
fn schema_zeroed_padding_validation_and_serde() {
    let schema = build_schema("PaddedItem", &[("flag", 1, 1), ("val", 4, 4)]);

    let mut buf = schema.zeroed_buffer();
    buf[0] = 1;
    buf[2] = 0xFF;
    let err = schema.validate_zeroed_padding(&buf);
    assert!(matches!(
        err,
        Err(SchemaError::NonZeroPadding {
            offset: 1,
            size: 3,
            ..
        })
    ));

    schema.zero_padding_bytes(&mut buf).expect("zero padding");
    schema.validate_zeroed_padding(&buf).expect("clean padding");

    let items: &[PaddedItem] = bytemuck::cast_slice(&buf);
    assert_eq!(items.len(), 1);
    assert_eq!((items[0].flag, items[0]._pad0), (1, [0, 0, 0]));

    let json = serde_json::to_string(&schema).expect("serialize");
    let decoded: StructLayoutSchema = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded, schema);

    let bad = StructLayoutSchema::build("Bad", &[FieldSpec::new("x", 3, 3)]);
    assert!(matches!(
        bad,
        Err(SchemaError::InvalidAlignment {
            align: 3,
            ..
        })
    ));
}

#[test]
fn uniform_packing_tightc_metal_std140() {
    let cases = [
        (PackingRule::TightC, [0, 1, 4], 5),
        (PackingRule::Std140, [0, 4, 7], 8),
        (PackingRule::Metal, [0, 4, 8], 9),
    ];
    for (rule, expected_offsets, expected_total) in cases {
        let mut cursor = 0;
        let got = [1, 3, 1].map(|slots| place_uniform_slot(rule, &mut cursor, slots));
        assert_eq!(got, expected_offsets);
        assert_eq!(cursor, expected_total);
    }
}

#[test]
fn uniform_packing_matches_struct_schema() {
    let mut packing = UniformPacking::new(PackingRule::Std140);
    for (name, slots) in [("time", 1), ("resolution", 2), ("color", 4)] {
        packing.place(name, slots);
    }
    let offsets: Vec<_> = packing.slots().iter().map(|s| s.byte_offset).collect();
    assert_eq!(offsets, [0, 8, 16]);
    assert_eq!((packing.total_float_slots(), packing.total_bytes()), (8, 32));

    let schema =
        build_schema("GlowUniforms", &[("time", 4, 4), ("resolution", 8, 8), ("color", 16, 16)]);
    assert!(packing.verify_matches_schema(&schema));

    let mismatched =
        build_schema("TightUniforms", &[("time", 4, 4), ("resolution", 8, 4), ("color", 16, 4)]);
    assert!(!packing.verify_matches_schema(&mismatched));
}

#[test]
fn ui_style_64_byte_pod_and_taffy_layout() {
    assert_eq!(core::mem::size_of::<LunariaUiStyle>(), 64);
    assert_eq!(core::mem::size_of::<LunariaLayoutRect>(), 16);

    let mut root = sized(200.0, 100.0);
    root.display = DisplayMode::Flex as u8;
    root.flex_dir = FlexDirection::Row as u8;
    root.padding = [10.0, 10.0, 5.0, 5.0];
    root.gap = [8.0, 0.0];

    let raw = bytemuck::bytes_of(&root);
    assert_eq!(raw.len(), 64);
    let roundtrip: &LunariaUiStyle = bytemuck::from_bytes(raw);
    assert_eq!(roundtrip.size, [200.0, 100.0]);

    let nodes = [root, sized(40.0, 30.0), sized(50.0, 60.0)];
    let rects = compute_ui_layout(&nodes, &[-1, 0, 0], 400.0, 300.0).expect("layout succeeds");
    let expected =
        [rect(0.0, 0.0, 200.0, 100.0), rect(10.0, 5.0, 40.0, 30.0), rect(58.0, 5.0, 50.0, 60.0)];
    assert_eq!(rects, expected);
}

#[test]
fn ui_layout_validation_errors() {
    let s = LunariaUiStyle::default();
    let r1 = compute_ui_layout(&[s], &[], 100.0, 100.0);
    assert!(matches!(
        r1,
        Err(LayoutError::LengthMismatch {
            styles: 1,
            parents: 0
        })
    ));
    assert_eq!(
        compute_ui_layout(&[s, s], &[-1, -1], 100.0, 100.0),
        Err(LayoutError::MultipleRoots)
    );
    let r3 = compute_ui_layout(&[s], &[0], 100.0, 100.0);
    assert!(matches!(
        r3,
        Err(LayoutError::InvalidParent {
            node: 0,
            parent: 0
        })
    ));
}

#[test]
fn c_abi_arena_and_layout_roundtrip() {
    let arena = lunaria_arena_create(4096);
    assert!(!arena.is_null());

    // SAFETY: `arena` is a live handle returned by `lunaria_arena_create`.
    unsafe {
        assert_eq!((lunaria_arena_capacity(arena), lunaria_arena_used_len(arena)), (4096, 0));

        let style_ptr = alloc_pod::<LunariaUiStyle>(arena, 2);
        assert!(!style_ptr.is_null() && lunaria_arena_used_len(arena) >= 128);

        let styles = std::slice::from_raw_parts_mut(style_ptr, 2);
        assert_eq!(styles[0].size, [0.0, 0.0]);
        styles[0] = sized(120.0, 80.0);
        styles[0].flex_dir = FlexDirection::Column as u8;
        styles[1] = sized(60.0, 20.0);
        styles[1].margin = [4.0, 0.0, 6.0, 0.0];

        let parents = [-1_i32, 0_i32];
        let rect_ptr = alloc_pod::<LunariaLayoutRect>(arena, 2);
        assert!(!rect_ptr.is_null());

        let status =
            lunaria_compute_ui_layout(style_ptr, parents.as_ptr(), 2, 300.0, 200.0, rect_ptr);
        assert_eq!(status, LUNARIA_OK);

        let rects = std::slice::from_raw_parts(rect_ptr, 2);
        assert_eq!(rects, [rect(0.0, 0.0, 120.0, 80.0), rect(4.0, 6.0, 60.0, 20.0)]);

        lunaria_arena_reset(arena);
        assert_eq!(lunaria_arena_used_len(arena), 0);
        assert_eq!((lunaria_arena_used_len(null()), lunaria_arena_capacity(null())), (0, 0));
        assert!(lunaria_alloc_slice(null_mut(), 8, 8, 1).is_null());
        assert!(lunaria_alloc_slice(arena, 8, 3, 1).is_null());
        let null_err =
            lunaria_compute_ui_layout(null(), parents.as_ptr(), 2, 100.0, 100.0, rect_ptr);
        assert_eq!(null_err, LUNARIA_ERR_INVALID_ARG);

        lunaria_arena_destroy(null_mut());
        lunaria_arena_destroy(arena);
    }
}
