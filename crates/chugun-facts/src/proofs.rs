//! Proofs and property checks of the encodings. `docs/VERIFICATION.md` lists the properties.

use crate::codec::{Codec, DecodeError, decode, encode};
use crate::model::{DefRow, ExportedRow, Instance, LayoutRow, MacroRow, TypeRow, UseRow};

/// Any input that decodes re-encodes to the same bytes, and the value decodes back.
fn canonical<T: Codec + PartialEq + std::fmt::Debug>(bytes: &[u8]) {
    if let Ok(value) = decode::<T>(bytes) {
        let again = encode(&value).unwrap();
        assert_eq!(again, bytes);
        assert_eq!(decode::<T>(&again), Ok(value));
    }
}

#[cfg(kani)]
mod kani_rows {
    use super::*;

    /// A fixed width row accepts exactly its own encodings: decode of encode is the
    /// identity, and encode of decode is the identity on every accepted input.
    macro_rules! row_proof {
        ($name:ident, $t:ty, $len:expr, $unwind:literal) => {
            #[kani::proof]
            #[kani::unwind($unwind)]
            fn $name() {
                let bytes: [u8; $len] = kani::any();
                canonical::<$t>(&bytes);
            }
        };
    }

    row_proof!(use_row, UseRow, 17, 20);
    row_proof!(type_row, TypeRow, 17, 20);
    row_proof!(def_row, DefRow, 26, 29);
    row_proof!(macro_row, MacroRow, 17, 20);
    row_proof!(layout_row, LayoutRow, 17, 20);
    row_proof!(exported_row, ExportedRow, 9, 12);
    row_proof!(instance, Instance, 86, 89);
    row_proof!(int64, u64, 8, 11);
    row_proof!(flag, bool, 1, 4);
}

#[cfg(kani)]
mod kani_sequences {
    use super::*;
    use crate::model::{Facts, IfaceItem};

    /// A length prefixed sequence decodes in one way only. The element type is a byte, so
    /// the proof covers the sequence logic that every table shares; the rows have their own
    /// proofs.
    #[kani::proof]
    #[kani::unwind(9)]
    fn sequence() {
        let bytes: [u8; 7] = kani::any();
        canonical::<Vec<u8>>(&bytes);
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn optional() {
        let bytes: [u8; 5] = kani::any();
        canonical::<Option<u32>>(&bytes);
    }

    /// The container refuses input that is not a fact file, without a panic.
    #[kani::proof]
    #[kani::unwind(12)]
    fn container_refuses_foreign_input() {
        let bytes: [u8; 8] = kani::any();
        let r = decode::<Facts>(&bytes);
        assert!(r.is_err());
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use crate::model::{
        AbiKind, AllocFacts, AllocatorKind, DefKind, ExportLevel, Facts, FileRow, Header,
        IfaceField, IfaceItem, ImplRow, InputRow, InstanceKind, MacroKind, TypeKind, UnitKind,
        UseKind, Vis,
    };
    use proptest::prelude::*;

    fn arb_use() -> impl Strategy<Value = UseRow> {
        (
            any::<u32>(),
            any::<u32>(),
            any::<u32>(),
            any::<u32>(),
            0u8..5,
        )
            .prop_map(|(file, lo, hi, def, k)| UseRow {
                file,
                lo,
                hi,
                def,
                kind: [
                    UseKind::Read,
                    UseKind::Write,
                    UseKind::Call,
                    UseKind::Impl,
                    UseKind::Import,
                ][k as usize],
            })
    }

    fn arb_def() -> impl Strategy<Value = DefRow> {
        (any::<[u32; 5]>(), 0u8..18, 0u8..3).prop_map(|(v, k, vis)| DefRow {
            key: v[0],
            name: v[1],
            kind: decode(&[k]).unwrap_or(DefKind::Other),
            vis: [Vis::Public, Vis::Restricted, Vis::Private][vis as usize],
            file: v[2],
            lo: v[3],
            hi: v[4],
        })
    }

    fn arb_iface() -> impl Strategy<Value = IfaceItem> {
        (
            any::<u32>(),
            any::<u8>(),
            any::<u16>(),
            any::<u32>(),
            proptest::collection::vec((any::<u32>(), any::<u32>()), 0..4),
        )
            .prop_map(|(key, flags, generics, sig, fields)| IfaceItem {
                key,
                kind: DefKind::Struct,
                vis: Vis::Public,
                flags,
                generics,
                sig,
                fields: fields
                    .into_iter()
                    .map(|(name, ty)| IfaceField { name, ty })
                    .collect(),
            })
    }

    fn arb_instance() -> impl Strategy<Value = Instance> {
        (
            any::<[u32; 5]>(),
            any::<[u8; 32]>(),
            any::<[u8; 32]>(),
            any::<u8>(),
        )
            .prop_map(|(v, body, positions, flags)| Instance {
                def: v[0],
                symbol: v[1],
                kind: InstanceKind::Closure,
                flags,
                abi: v[2],
                body,
                positions,
                blocks: v[3],
                statements: v[4],
            })
    }

    type Strings = Vec<String>;

    fn arb_facts() -> impl Strategy<Value = Facts> {
        (
            (
                ".{0,12}",
                ".{0,12}",
                proptest::collection::vec(".{0,8}", 0..4),
            ),
            proptest::collection::vec(
                (".{0,12}", any::<[u8; 32]>(), any::<u32>(), any::<bool>()),
                0..3,
            ),
            proptest::collection::vec(".{0,10}", 0..5),
            (
                proptest::collection::vec(arb_def(), 0..4),
                proptest::collection::vec(arb_use(), 0..6),
                proptest::collection::vec(arb_iface(), 0..3),
                proptest::collection::vec(arb_instance(), 0..3),
            ),
            (
                any::<u64>(),
                any::<u64>(),
                any::<bool>(),
                proptest::collection::vec(any::<u32>(), 0..3),
            ),
        )
            .prop_map(
                |(
                    (toolchain, crate_name, argv),
                    files,
                    names,
                    (defs, uses, iface, instances),
                    (size, align, alloc, items),
                ): ((String, String, Strings), _, Strings, _, _)| Facts {
                    header: Header {
                        toolchain,
                        producer: "p".into(),
                        crate_name,
                        unit: UnitKind::Test,
                        sections: 15,
                        cwd: "/w".into(),
                        argv,
                    },
                    files: files
                        .iter()
                        .map(|(path, digest, len, external)| FileRow {
                            path: path.clone(),
                            digest: *digest,
                            len: *len,
                            external: *external,
                        })
                        .collect(),
                    inputs: files
                        .into_iter()
                        .map(|(path, digest, _, _)| InputRow { path, digest })
                        .collect(),
                    names,
                    defs,
                    uses,
                    types: vec![TypeRow {
                        file: 0,
                        lo: 1,
                        hi: 2,
                        ty: 3,
                        kind: TypeKind::Pat,
                    }],
                    impls: vec![ImplRow {
                        def: 1,
                        trait_ref: 2,
                        self_ty: 3,
                        file: 4,
                        lo: 5,
                        hi: 6,
                    }],
                    macros: vec![MacroRow {
                        file: 0,
                        lo: 1,
                        hi: 2,
                        kind: MacroKind::Derive,
                        suppressed: 3,
                    }],
                    iface,
                    instances,
                    layouts: vec![LayoutRow {
                        ty: 1,
                        size,
                        align,
                        abi: AbiKind::ScalarPair,
                    }],
                    exported: vec![ExportedRow {
                        key: 1,
                        symbol: 2,
                        level: ExportLevel::Rust,
                    }],
                    alloc: AllocFacts {
                        has_global_allocator: alloc,
                        has_alloc_error_handler: !alloc,
                        kind: AllocatorKind::Global,
                        items,
                    },
                },
            )
    }

    proptest! {
        #[test]
        fn facts_round_trip(facts in arb_facts()) {
            let bytes = encode(&facts).unwrap();
            prop_assert_eq!(decode::<Facts>(&bytes), Ok(facts));
        }

        #[test]
        fn a_strict_prefix_never_decodes(facts in arb_facts(), cut in any::<proptest::sample::Index>()) {
            let bytes = encode(&facts).unwrap();
            let at = cut.index(bytes.len());
            prop_assert!(decode::<Facts>(&bytes[..at]).is_err());
        }

        #[test]
        fn decode_of_any_bytes_is_canonical(bytes in proptest::collection::vec(any::<u8>(), 0..64)) {
            canonical::<Vec<UseRow>>(&bytes);
            canonical::<Vec<DefRow>>(&bytes);
            canonical::<Instance>(&bytes);
            canonical::<Vec<String>>(&bytes);
            let _ = decode::<Facts>(&bytes);
        }

        #[test]
        fn a_flipped_byte_of_a_use_row_changes_the_value_or_fails(row in arb_use(), at in 0usize..17, bit in 0u8..8) {
            let mut bytes = encode(&row).unwrap();
            bytes[at] ^= 1 << bit;
            prop_assert_ne!(decode::<UseRow>(&bytes).ok(), Some(row));
        }

        #[test]
        fn a_huge_length_prefix_is_refused_without_allocating(len in 1_000u32..u32::MAX) {
            let mut bytes = len.to_le_bytes().to_vec();
            bytes.extend_from_slice(&[0; 8]);
            prop_assert_eq!(decode::<Vec<UseRow>>(&bytes), Err(DecodeError::Truncated));
        }
    }

    #[test]
    fn use_row_has_the_documented_layout() {
        let row = UseRow {
            file: 1,
            lo: 2,
            hi: 3,
            def: 4,
            kind: UseKind::Import,
        };
        let expected: [u8; 17] = [1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0, 4];
        assert_eq!(encode(&row).unwrap(), expected);
        assert_eq!(encode(&"ab".to_owned()).unwrap(), [2, 0, 0, 0, b'a', b'b']);
        assert_eq!(decode::<bool>(&[2]), Err(DecodeError::BadBool));
    }
}
