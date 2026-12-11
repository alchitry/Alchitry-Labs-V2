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
