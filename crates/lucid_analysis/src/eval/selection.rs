use crate::value::{Value, Width};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SelectionError {
    NotArray,
    NotSimple,
    OutOfBounds,
    InvalidRange,
}

pub(crate) fn array_index(
    value: &Value,
    width: &Width,
    index: Option<i64>,
) -> Result<(Value, Width), SelectionError> {
    let element_width = width
        .array_element()
        .ok_or(SelectionError::NotArray)?
        .clone();
    let Some(index) = index else {
        return Ok((Value::Undefined(element_width.clone()), element_width));
    };
    let Some(size) = width.array_size() else {
        return Ok((Value::Undefined(element_width.clone()), element_width));
    };
    let index = if index < 0 {
        i64::from(size).saturating_add(index)
    } else {
        index
    };
    if index < 0 || index >= i64::from(size) {
        return Err(SelectionError::OutOfBounds);
    }
    let selected = match value {
        Value::Array(values) => values
            .get(index as usize)
            .cloned()
            .ok_or(SelectionError::OutOfBounds)?,
        Value::Undefined(_) => Value::Undefined(element_width.clone()),
        _ => return Err(SelectionError::NotArray),
    };
    Ok((selected, element_width))
}

pub(crate) fn bit_index(
    value: &Value,
    width: &Width,
    index: Option<i64>,
) -> Result<(Value, Width), SelectionError> {
    if !width.is_simple() {
        return Err(SelectionError::NotSimple);
    }
    let selected_width = width.select_bits(1).ok_or(SelectionError::NotSimple)?;
    let Some(index) = index else {
        return Ok((Value::Undefined(selected_width.clone()), selected_width));
    };
    let bit_width = match width {
        Width::Bits(width) => *width,
        Width::UnknownBits => {
            return Ok((Value::Undefined(selected_width.clone()), selected_width));
        }
        _ => return Err(SelectionError::NotSimple),
    };
    let index = if index < 0 {
        i64::from(bit_width).saturating_add(index)
    } else {
        index
    };
    if index < 0 || index >= i64::from(bit_width) {
        return Err(SelectionError::OutOfBounds);
    }
    let selected = match value {
        Value::Bits(bits) => Value::Bits(crate::value::BitList::new(
            vec![
                *bits
                    .bits
                    .get(index as usize)
                    .ok_or(SelectionError::OutOfBounds)?,
            ],
            false,
        )),
        Value::Undefined(_) => Value::Undefined(selected_width.clone()),
        _ => return Err(SelectionError::NotSimple),
    };
    Ok((selected, selected_width))
}

pub(crate) fn bit_range(
    value: &Value,
    width: &Width,
    low: Option<i64>,
    result_width: Option<u32>,
) -> Result<(Value, Width), SelectionError> {
    let selected_width = match (width, result_width) {
        (Width::Bits(_), Some(size)) => Width::Bits(size),
        (Width::Bits(_), None) | (Width::UnknownBits, _) => Width::UnknownBits,
        (Width::Array(_, element), Some(size)) => Width::Array(size, element.clone()),
        (Width::Array(_, element), None) | (Width::UnknownArray(element), _) => {
            Width::UnknownArray(element.clone())
        }
        _ => return Err(SelectionError::NotSimple),
    };
    let Some(low) = low else {
        return Ok((Value::Undefined(selected_width.clone()), selected_width));
    };
    let Some(result_width) = result_width else {
        return Ok((Value::Undefined(selected_width.clone()), selected_width));
    };
    let high = low
        .checked_add(i64::from(result_width))
        .and_then(|end| end.checked_sub(1))
        .ok_or(SelectionError::InvalidRange)?;
    let dimension = match width {
        Width::Bits(width) | Width::Array(width, _) => *width,
        Width::UnknownBits | Width::UnknownArray(_) => {
            return Ok((Value::Undefined(selected_width.clone()), selected_width));
        }
        _ => return Err(SelectionError::NotSimple),
    };
    if low < 0 || high >= i64::from(dimension) {
        return Err(SelectionError::OutOfBounds);
    }
    let selected = match value {
        Value::Bits(bits) if matches!(width, Width::Bits(_)) => {
            Value::Bits(crate::value::BitList::new(
                bits.bits
                    .get(low as usize..=high as usize)
                    .ok_or(SelectionError::OutOfBounds)?
                    .to_vec(),
                false,
            ))
        }
        Value::Array(values) if matches!(width, Width::Array(_, _)) => Value::Array(
            values
                .get(low as usize..=high as usize)
                .ok_or(SelectionError::OutOfBounds)?
                .to_vec(),
        ),
        Value::Undefined(_) => Value::Undefined(selected_width.clone()),
        _ => return Err(SelectionError::NotSimple),
    };
    Ok((selected, selected_width))
}
