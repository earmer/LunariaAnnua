use bytemuck::{Pod, Zeroable};
use lunaria_ffi::{
    DisplayMode, FieldSpec, FlexDirection, LayoutError, LunariaLayoutRect, LunariaUiStyle,
    PackingRule, SchemaError, StructLayoutSchema, UniformPacking, c_abi, compute_ui_layout,
    place_uniform_slot,
};

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
struct PaddedItem {
    flag: u8,
    _pad0: [u8; 3],
    val: f32,
}

#[test]
fn schema_inserts_internal_and_trailing_padding() {
    let schema = StructLayoutSchema::build(
        "PaddedItem",
        &[FieldSpec::new("flag", 1, 1), FieldSpec::new("val", 4, 4)],
    )
    .expect("valid schema");

    assert_eq!(schema.size, 8);
    assert_eq!(schema.align, 4);
    assert!(schema.has_zero_implicit_padding());
    assert!(schema.matches_pod_type::<PaddedItem>());
    assert_eq!(schema.fields.len(), 3);
    assert_eq!(schema.fields[1].name, "_pad0");
    assert!(schema.fields[1].is_padding);
    assert_eq!(schema.fields[1].offset, 1);
    assert_eq!(schema.fields[1].size, 3);

    let trailing = StructLayoutSchema::build(
        "Trailing",
        &[FieldSpec::new("a", 4, 4), FieldSpec::new("b", 1, 1)],
    )
    .expect("valid schema");
    assert_eq!(trailing.size, 8);
    assert_eq!(trailing.align, 4);
    assert!(trailing.has_zero_implicit_padding());
    assert_eq!(trailing.padding_fields().count(), 1);
    let pad = trailing.padding_fields().next().expect("trailing pad");
    assert_eq!((pad.name.as_str(), pad.offset, pad.size), ("_pad0", 5, 3));
}

#[test]
fn schema_zeroed_padding_validation_and_serde() {
    let schema = StructLayoutSchema::build(
        "PaddedItem",
        &[FieldSpec::new("flag", 1, 1), FieldSpec::new("val", 4, 4)],
    )
    .expect("valid schema");

    let mut buf = schema.zeroed_buffer();
    buf[0] = 1;
    buf[2] = 0xFF; // dirty padding byte
    assert!(matches!(
        schema.validate_zeroed_padding(&buf),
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
    assert_eq!(items[0].flag, 1);
    assert_eq!(items[0]._pad0, [0, 0, 0]);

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
    // Sequence: float (1), vec3 (3), float (1)
    let mut c_tight = 0;
    assert_eq!(place_uniform_slot(PackingRule::TightC, &mut c_tight, 1), 0);
    assert_eq!(place_uniform_slot(PackingRule::TightC, &mut c_tight, 3), 1);
    assert_eq!(place_uniform_slot(PackingRule::TightC, &mut c_tight, 1), 4);
    assert_eq!(c_tight, 5);

    // Std140: vec3 aligns to 4, occupies 3 slots -> next float fits at slot 7
    let mut c_std140 = 0;
    assert_eq!(place_uniform_slot(PackingRule::Std140, &mut c_std140, 1), 0);
    assert_eq!(place_uniform_slot(PackingRule::Std140, &mut c_std140, 3), 4);
    assert_eq!(place_uniform_slot(PackingRule::Std140, &mut c_std140, 1), 7);
    assert_eq!(c_std140, 8);

    // Metal: vec3 aligns to 4 and occupies 4 slots -> next float starts at slot 8
    let mut c_metal = 0;
    assert_eq!(place_uniform_slot(PackingRule::Metal, &mut c_metal, 1), 0);
    assert_eq!(place_uniform_slot(PackingRule::Metal, &mut c_metal, 3), 4);
    assert_eq!(place_uniform_slot(PackingRule::Metal, &mut c_metal, 1), 8);
    assert_eq!(c_metal, 9);
}

#[test]
fn uniform_packing_matches_struct_schema() {
    let mut packing = UniformPacking::new(PackingRule::Std140);
    packing.place("time", 1);
    packing.place("resolution", 2);
    packing.place("color", 4);

    assert_eq!(packing.slots()[0].byte_offset, 0);
    assert_eq!(packing.slots()[1].byte_offset, 8); // vec2 aligned to 2 floats = 8 bytes
    assert_eq!(packing.slots()[2].byte_offset, 16); // vec4 aligned to 4 floats = 16 bytes
    assert_eq!(packing.total_float_slots(), 8);
    assert_eq!(packing.total_bytes(), 32);

    let schema = StructLayoutSchema::build(
        "GlowUniforms",
        &[
            FieldSpec::new("time", 4, 4),
            FieldSpec::new("resolution", 8, 8),
            FieldSpec::new("color", 16, 16),
        ],
    )
    .expect("valid schema");
    assert!(packing.verify_matches_schema(&schema));

    let mismatched = StructLayoutSchema::build(
        "TightUniforms",
        &[
            FieldSpec::new("time", 4, 4),
            FieldSpec::new("resolution", 8, 4),
            FieldSpec::new("color", 16, 4),
        ],
    )
    .expect("valid schema");
    assert!(!packing.verify_matches_schema(&mismatched));
}

#[test]
fn ui_style_64_byte_pod_and_taffy_layout() {
    assert_eq!(core::mem::size_of::<LunariaUiStyle>(), 64);
    assert_eq!(core::mem::size_of::<LunariaLayoutRect>(), 16);

    let root = LunariaUiStyle {
        display: DisplayMode::Flex as u8,
        flex_dir: FlexDirection::Row as u8,
        size: [200.0, 100.0],
        padding: [10.0, 10.0, 5.0, 5.0],
        gap: [8.0, 0.0],
        ..LunariaUiStyle::default()
    };
    let child_a = LunariaUiStyle {
        size: [40.0, 30.0],
        ..LunariaUiStyle::default()
    };
    let child_b = LunariaUiStyle {
        size: [50.0, 60.0],
        ..LunariaUiStyle::default()
    };

    // Verify Pod byte roundtrip.
    let raw = bytemuck::bytes_of(&root);
    assert_eq!(raw.len(), 64);
    let roundtrip: &LunariaUiStyle = bytemuck::from_bytes(raw);
    assert_eq!(roundtrip.size, [200.0, 100.0]);

    let rects = compute_ui_layout(&[root, child_a, child_b], &[-1, 0, 0], 400.0, 300.0)
        .expect("layout succeeds");
    assert_eq!(rects.len(), 3);
    assert_eq!(
        rects[0],
        LunariaLayoutRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0
        }
    );
    assert_eq!(
        rects[1],
        LunariaLayoutRect {
            x: 10.0,
            y: 5.0,
            width: 40.0,
            height: 30.0
        }
    );
    assert_eq!(
        rects[2],
        LunariaLayoutRect {
            x: 58.0,
            y: 5.0,
            width: 50.0,
            height: 60.0
        }
    );
}

#[test]
fn ui_layout_validation_errors() {
    let style = LunariaUiStyle::default();
    assert!(matches!(
        compute_ui_layout(&[style], &[], 100.0, 100.0),
        Err(LayoutError::LengthMismatch {
            styles: 1,
            parents: 0
        })
    ));
    assert!(matches!(
        compute_ui_layout(&[style, style], &[-1, -1], 100.0, 100.0),
        Err(LayoutError::MultipleRoots)
    ));
    assert!(matches!(
        compute_ui_layout(&[style], &[0], 100.0, 100.0),
        Err(LayoutError::InvalidParent {
            node: 0,
            parent: 0
        })
    ));
}

#[test]
fn c_abi_arena_and_layout_roundtrip() {
    let arena = c_abi::lunaria_arena_create(4096);
    assert!(!arena.is_null());

    // SAFETY: `arena` is a live handle returned by `lunaria_arena_create`.
    unsafe {
        assert_eq!(c_abi::lunaria_arena_capacity(arena), 4096);
        assert_eq!(c_abi::lunaria_arena_used_len(arena), 0);

        let style_ptr = c_abi::lunaria_alloc_slice(
            arena,
            core::mem::size_of::<LunariaUiStyle>(),
            core::mem::align_of::<LunariaUiStyle>(),
            2,
        )
        .cast::<LunariaUiStyle>();
        assert!(!style_ptr.is_null());
        assert!(c_abi::lunaria_arena_used_len(arena) >= 128);

        // Newly allocated slice is zero-initialized.
        let styles = std::slice::from_raw_parts_mut(style_ptr, 2);
        assert_eq!(styles[0].size, [0.0, 0.0]);
        styles[0] = LunariaUiStyle {
            flex_dir: FlexDirection::Column as u8,
            size: [120.0, 80.0],
            ..LunariaUiStyle::default()
        };
        styles[1] = LunariaUiStyle {
            size: [60.0, 20.0],
            margin: [4.0, 0.0, 6.0, 0.0],
            ..LunariaUiStyle::default()
        };

        let parents = [-1_i32, 0_i32];
        let rect_ptr = c_abi::lunaria_alloc_slice(
            arena,
            core::mem::size_of::<LunariaLayoutRect>(),
            core::mem::align_of::<LunariaLayoutRect>(),
            2,
        )
        .cast::<LunariaLayoutRect>();
        assert!(!rect_ptr.is_null());

        let status = c_abi::lunaria_compute_ui_layout(
            style_ptr,
            parents.as_ptr(),
            2,
            300.0,
            200.0,
            rect_ptr,
        );
        assert_eq!(status, c_abi::LUNARIA_OK);

        let rects = std::slice::from_raw_parts(rect_ptr, 2);
        assert_eq!(
            rects[0],
            LunariaLayoutRect {
                x: 0.0,
                y: 0.0,
                width: 120.0,
                height: 80.0
            }
        );
        assert_eq!(
            rects[1],
            LunariaLayoutRect {
                x: 4.0,
                y: 6.0,
                width: 60.0,
                height: 20.0
            }
        );

        c_abi::lunaria_arena_reset(arena);
        assert_eq!(c_abi::lunaria_arena_used_len(arena), 0);

        // Null-safety checks.
        assert_eq!(c_abi::lunaria_arena_used_len(std::ptr::null()), 0);
        assert_eq!(c_abi::lunaria_arena_capacity(std::ptr::null()), 0);
        assert!(c_abi::lunaria_alloc_slice(std::ptr::null_mut(), 8, 8, 1).is_null());
        assert!(c_abi::lunaria_alloc_slice(arena, 8, 3, 1).is_null());
        assert_eq!(
            c_abi::lunaria_compute_ui_layout(
                std::ptr::null(),
                parents.as_ptr(),
                2,
                100.0,
                100.0,
                rect_ptr,
            ),
            c_abi::LUNARIA_ERR_INVALID_ARG
        );

        c_abi::lunaria_arena_destroy(std::ptr::null_mut());
        c_abi::lunaria_arena_destroy(arena);
    }
}
