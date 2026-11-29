//! Pure bytecode instruction encoding and `.lbc` container format/decoder tests (no VM execution).

mod common;

use common::{abc, fn_meta, halt, imm, lbc_header, seal_lbc_payload};
use lunaria_vm::Opcode::*;
use lunaria_vm::{
    DebugInfo, DecodeError, I24_MAX, I24_MIN, Instruction, LBC_FLAG_HAS_DEBUG_INFO,
    LBC_FLAG_HAS_HOST_IMPORTS, Module,
};

#[test]
fn instruction_abc_ad_and_e_encoding_roundtrip() {
    let insn_abc = abc(AddI64, 3, 4, 5);
    assert_eq!(insn_abc.opcode(), Some(AddI64));
    assert_eq!((insn_abc.a(), insn_abc.b(), insn_abc.c()), (3, 4, 5));

    let insn_ad = imm(7, -1234);
    assert_eq!(insn_ad.opcode(), Some(LoadImm));
    assert_eq!((insn_ad.a(), insn_ad.sd()), (7, -1234));

    let e_neg = Instruction::e(JmpBack, -42);
    assert_eq!(e_neg.opcode(), Some(JmpBack));
    assert_eq!(e_neg.e_offset(), -42);
    assert_eq!(Instruction::e(Jmp, I24_MIN).e_offset(), I24_MIN);
    assert_eq!(Instruction::e(Jmp, I24_MAX).e_offset(), I24_MAX);
}

#[test]
fn lbc_encode_decode_roundtrip_and_header_errors() {
    let module = Module::new(
        vec![fn_meta(0, 2, 8)],
        vec![0xDEAD_BEEF_CAFE_BABE, 42],
        vec![abc(AddI64, 3, 4, 5), imm(7, -1234), Instruction::e(JmpBack, -42), halt()],
    );

    let bytes = module.encode();
    assert_eq!(&bytes[0..4], b"LUNA");
    assert_eq!(Module::decode(&bytes).expect("valid .lbc"), module);

    let mut bad_magic = bytes.clone();
    bad_magic[0] = b'X';
    assert!(matches!(Module::decode(&bad_magic), Err(DecodeError::InvalidMagic(_))));

    let mut bad_ver = bytes.clone();
    bad_ver[4] = 99;
    assert_eq!(Module::decode(&bad_ver), Err(DecodeError::UnsupportedVersion(99)));
    assert_eq!(Module::decode(&bytes[..10]), Err(DecodeError::UnexpectedEof));
}

#[test]
fn lbc_crc32_bitflip_corruption_rejected() {
    let module = Module::new(vec![], vec![42], vec![imm(0, 7), halt()]);
    let mut bytes = module.encode();
    assert_eq!(Module::decode(&bytes), Ok(module));
    let mid = bytes.len() - 6;
    bytes[mid] ^= 0x01;
    assert!(matches!(Module::decode(&bytes), Err(DecodeError::ChecksumMismatch { .. })));
}

#[test]
fn lbc_roundtrip_preserves_host_imports() {
    let module = Module::new(vec![], vec![], vec![halt()])
        .with_host_imports(vec!["add_pair".to_owned(), "std.io.__println_i64".to_owned()]);
    let decoded = Module::decode(&module.encode()).expect("valid .lbc with host_imports");
    assert_eq!(decoded, module);
}

#[test]
fn lbc_decoder_rejects_oom_bombs_unknown_flags_and_uleb_overflow() {
    for bytes in [
        lbc_header(0, u32::MAX, 0, 0, &[]),
        lbc_header(LBC_FLAG_HAS_HOST_IMPORTS, 0, 0, 0, &u32::MAX.to_le_bytes()),
        lbc_header(
            LBC_FLAG_HAS_DEBUG_INFO,
            0,
            0,
            0,
            &[0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F],
        ),
        // Unknown flag bit 0x0004
        lbc_header(0x0004, 0, 0, 0, &[]),
        // 5th-byte uleb32 overflow (high nibble 0x10 != 0)
        lbc_header(
            LBC_FLAG_HAS_DEBUG_INFO,
            0,
            0,
            0,
            &[0, 0, 0, 0, 0, 0, 0, 0, 0x80, 0x80, 0x80, 0x80, 0x10],
        ),
    ] {
        assert_eq!(Module::decode(&bytes), Err(DecodeError::UnexpectedEof));
    }
}

#[test]
fn lbc_decoder_rejects_trailing_bytes() {
    let valid = Module::new(vec![], vec![], vec![halt()]).encode();
    let mut payload = valid[..valid.len() - 4].to_vec();
    payload.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
    assert_eq!(Module::decode(&seal_lbc_payload(payload)), Err(DecodeError::TrailingBytes));
}

#[test]
fn lbc_decoder_rejects_out_of_range_function_entry_pc() {
    let bad_fn = Module::new(vec![fn_meta(5, 0, 1)], vec![], vec![halt()]).encode();
    assert_eq!(
        Module::decode(&bad_fn),
        Err(DecodeError::InvalidFunctionEntryPc {
            fn_index: 0,
            entry_pc: 5,
            code_len: 1,
        })
    );
}

#[test]
fn lbc_decoder_rejects_out_of_range_debug_file_id() {
    let mut dbg = DebugInfo::default();
    dbg.files.push("main.luna".to_owned());
    dbg.func_names.push("main".to_owned());
    dbg.push_line(0, 3, 10);
    let bad_dbg =
        Module::new(vec![fn_meta(0, 0, 1)], vec![], vec![halt()]).with_debug(Some(dbg)).encode();
    assert_eq!(
        Module::decode(&bad_dbg),
        Err(DecodeError::InvalidDebugFileId {
            line_index: 0,
            file_id: 3,
            files_len: 1,
        })
    );
}
