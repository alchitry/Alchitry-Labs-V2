use num_bigint::BigInt;

use lucid_analysis::value::{Bit, BitList, Constness, ExprInfo, Value, Width};

#[test]
fn bit_lists_support_arbitrary_width_and_signed_twos_complement() {
    let value = (BigInt::from(1u8) << 127) + BigInt::from(17u8);
    let bits = BitList::from_bigint(&value, 129, false);
    assert_eq!(bits.to_bigint(false), Some(value));

    let negative = BitList::from_bigint(&BigInt::from(-7), 8, true);
    assert_eq!(negative.to_bigint(true), Some(BigInt::from(-7)));
    assert_eq!(BitList::minimum_bits(&BigInt::from(-1)), 1);
    assert_eq!(BitList::minimum_bits(&BigInt::from(-8)), 4);
}

#[test]
fn four_state_bits_propagate_unknowns_through_boolean_operators() {
    assert_eq!(Bit::B0.and(Bit::Bx), Bit::B0);
    assert_eq!(Bit::B1.and(Bit::Bz), Bit::Bx);
    assert_eq!(Bit::B1.or(Bit::Bx), Bit::B1);
    assert_eq!(Bit::B0.xor(Bit::Bz), Bit::Bx);
    assert_eq!(Bit::Bz.invert(), Bit::Bx);

    let unknown = Value::Bits(BitList::new(vec![Bit::Bx, Bit::B0], false));
    assert_eq!(unknown.logical_truth(), Bit::Bx);
    let known_true = Value::Bits(BitList::new(vec![Bit::B0, Bit::B1], false));
    assert_eq!(known_true.logical_truth(), Bit::B1);
}

#[test]
fn widths_check_dimensions_truncation_and_merge() {
    let target = Width::Array(2, Box::new(Width::Bits(4)));
    let source = Width::Array(2, Box::new(Width::Bits(8)));
    assert!(!target.can_assign(&source));
    assert!(target.will_truncate(&source));
    assert!(Width::Bits(4).can_assign(&Width::Bits(8)));
    assert_eq!(
        target.merge(&source),
        Some(Width::Array(2, Box::new(Width::Bits(8))))
    );
    assert!(!target.is_compatible_with(&Width::Array(3, Box::new(Width::Bits(4)))));
    assert_eq!(
        Width::UnknownBits.merge(&Width::Bits(12)),
        Some(Width::Bits(12))
    );
}

#[test]
fn bit_lists_parse_x_z_and_resize_without_losing_signed_extension() {
    let parsed = BitList::from_hex_digits("a_x", 8, false).unwrap();
    assert_eq!(parsed.bits[0], Bit::Bx);
    assert_eq!(parsed.bits[4], Bit::B0);
    assert_eq!(parsed.bits[5], Bit::B1);
    assert_eq!(parsed.bits[6], Bit::B0);

    let signed = BitList::new(vec![Bit::B1, Bit::B1], true).resize(5);
    assert_eq!(signed.bits, vec![Bit::B1; 5]);
    assert!(
        BitList::from_bigint(&BigInt::from(1), 0, false)
            .bits
            .is_empty()
    );
}

#[test]
fn constness_combines_by_the_least_constant_operand_and_poison_is_fixed() {
    assert_eq!(
        Constness::Constant.combine(Constness::Known),
        Constness::Known
    );
    assert_eq!(
        Constness::Fixed.combine(Constness::Dynamic),
        Constness::Dynamic
    );
    assert!(ExprInfo::poison().is_poisoned());
}

#[test]
fn bit_list_binary_and_decimal_parsing_and_char_formatting() {
    assert_eq!(Bit::B0.as_char(), '0');
    assert_eq!(Bit::B1.as_char(), '1');
    assert_eq!(Bit::Bx.as_char(), 'x');
    assert_eq!(Bit::Bz.as_char(), 'z');

    let bin = BitList::from_binary_digits("10_xz", 6, false).unwrap();
    assert_eq!(
        bin.bits,
        vec![Bit::Bz, Bit::Bx, Bit::B0, Bit::B1, Bit::B0, Bit::B0]
    );
    assert!(!bin.is_number());
    assert_eq!(bin.to_bigint(false), None);
    assert_eq!(BitList::from_binary_digits("2", 4, false), None);

    let dec_x = BitList::from_decimal_digits("1x", 4, false).unwrap();
    assert_eq!(dec_x.bits, vec![Bit::Bx; 4]);
    let dec = BitList::from_decimal_digits("1_00", 8, false).unwrap();
    assert_eq!(dec.to_bigint(false), Some(BigInt::from(100)));
}

#[test]
fn value_operations_support_arrays_reductions_and_undefined_propagation() {
    let a = Value::Array(vec![
        Value::Bits(BitList::from_binary_digits("1010", 4, false).unwrap()),
        Value::Bits(BitList::from_binary_digits("0101", 4, false).unwrap()),
    ]);
    let b = Value::Array(vec![
        Value::Bits(BitList::from_binary_digits("1100", 4, false).unwrap()),
        Value::Bits(BitList::from_binary_digits("0011", 4, false).unwrap()),
    ]);
    assert!(a.is_number());
    assert_eq!(a.logical_truth(), Bit::B1);

    let anded = a.bitwise_and(&b).unwrap();
    assert_eq!(
        anded,
        Value::Array(vec![
            Value::Bits(BitList::from_binary_digits("1000", 4, false).unwrap()),
            Value::Bits(BitList::from_binary_digits("0001", 4, false).unwrap()),
        ])
    );
    let ored = a.bitwise_or(&b).unwrap();
    let xored = a.bitwise_xor(&b).unwrap();
    assert_eq!(
        ored.reduce_or(),
        Some(Value::Bits(BitList::new(vec![Bit::B1], false)))
    );
    assert_eq!(
        xored.reduce_and(),
        Some(Value::Bits(BitList::new(vec![Bit::B0], false)))
    );
    assert_eq!(
        a.reduce_xor(),
        Some(Value::Bits(BitList::new(vec![Bit::B0], false)))
    );

    let inverted = a.invert().unwrap();
    assert_eq!(inverted.invert().unwrap(), a);

    let struct_val = Value::Struct(
        1,
        vec![(
            "f".to_owned(),
            Value::Bits(BitList::new(vec![Bit::B1], false)),
        )],
    );
    assert!(struct_val.invert().is_none());
    assert!(struct_val.reduce_or().is_none());
    assert_eq!(struct_val.logical_truth(), Bit::Bx);

    let undef = Value::Undefined(Width::UnknownBits);
    assert_eq!(
        undef.bitwise_and(&Value::Bits(BitList::new(vec![Bit::B1; 4], false))),
        Some(Value::Undefined(Width::Bits(4)))
    );
}

#[test]
fn width_can_assign_will_truncate_and_bit_count_overflow() {
    let unknown_arr = Width::UnknownArray(Box::new(Width::Bits(4)));
    let concrete_arr = Width::Array(2, Box::new(Width::Bits(8)));
    assert!(!unknown_arr.can_assign(&concrete_arr));
    assert!(unknown_arr.will_truncate(&concrete_arr));
    assert!(unknown_arr.is_unknown());
    assert!(Width::Struct(1).can_assign(&Width::Struct(1)));
    assert!(!Width::Struct(1).can_assign(&Width::Struct(2)));

    let huge = Width::Array(
        u32::MAX,
        Box::new(Width::Array(u32::MAX, Box::new(Width::Bits(u32::MAX)))),
    );
    assert_eq!(huge.bit_count(), None);
    assert_eq!(
        Width::Array(4, Box::new(Width::Bits(8))).bit_count(),
        Some(32)
    );
    assert_eq!(Width::Struct(1).bit_count(), None);
}

#[test]
fn bit_list_xz_extension_and_signed_literal_rules() {
    assert_eq!(BitList::minimum_signed_bits(&BigInt::from(0)), 1);
    assert_eq!(BitList::minimum_signed_bits(&BigInt::from(1)), 2);
    assert_eq!(BitList::minimum_signed_bits(&BigInt::from(7)), 4);
    assert_eq!(BitList::minimum_signed_bits(&BigInt::from(8)), 5);
    assert_eq!(BitList::minimum_signed_bits(&BigInt::from(-1)), 1);
    assert_eq!(BitList::minimum_signed_bits(&BigInt::from(-8)), 4);

    // IEEE 1800-2017 §5.7.1 literal padding: x/z MSB extends x/z; 0/1 MSB zero-pads even when signed.
    let hex_x = BitList::from_hex_digits("x0", 12, false).unwrap();
    assert_eq!(
        hex_x.bits,
        vec![
            Bit::B0,
            Bit::B0,
            Bit::B0,
            Bit::B0,
            Bit::Bx,
            Bit::Bx,
            Bit::Bx,
            Bit::Bx,
            Bit::Bx,
            Bit::Bx,
            Bit::Bx,
            Bit::Bx,
        ]
    );
    let hex_z = BitList::from_hex_digits("z0", 12, false).unwrap();
    assert_eq!(hex_z.bits[..4], [Bit::B0; 4]);
    assert_eq!(hex_z.bits[4..], [Bit::Bz; 8]);
    let hex_0x = BitList::from_hex_digits("0x", 12, false).unwrap();
    assert_eq!(hex_0x.bits[..4], [Bit::Bx; 4]);
    assert_eq!(hex_0x.bits[4..], [Bit::B0; 8]);

    let signed_hex_f = BitList::from_hex_digits("F", 8, true).unwrap();
    assert!(signed_hex_f.signed);
    assert_eq!(signed_hex_f.to_bigint(true), Some(BigInt::from(15)));

    let signed_hex_x = BitList::from_hex_digits("x", 8, true).unwrap();
    assert!(signed_hex_x.signed);
    assert_eq!(signed_hex_x.bits, vec![Bit::Bx; 8]);

    // BitList::resize x/z-extends when MSB is x/z, sign-extends when signed & MSB is 1, else 0-extends.
    assert_eq!(
        BitList::new(vec![Bit::Bx], false).resize(4).bits,
        vec![Bit::Bx; 4]
    );
    assert_eq!(
        BitList::new(vec![Bit::Bz], false).resize(4).bits,
        vec![Bit::Bz; 4]
    );
    assert_eq!(
        BitList::new(vec![Bit::B0, Bit::Bx], false).resize(4).bits,
        vec![Bit::B0, Bit::Bx, Bit::Bx, Bit::Bx]
    );
    assert_eq!(
        BitList::new(vec![Bit::Bx, Bit::B0], false).resize(4).bits,
        vec![Bit::Bx, Bit::B0, Bit::B0, Bit::B0]
    );
    assert_eq!(
        BitList::new(vec![Bit::Bx], true).resize(4).bits,
        vec![Bit::Bx; 4]
    );
    assert_eq!(
        BitList::new(vec![Bit::B0, Bit::B0, Bit::B0, Bit::B1], true)
            .resize(6)
            .to_bigint(true),
        Some(BigInt::from(-8))
    );
    assert_eq!(
        BitList::new(vec![Bit::B0, Bit::B0, Bit::B0, Bit::B1], false)
            .resize(6)
            .to_bigint(false),
        Some(BigInt::from(8))
    );
}
