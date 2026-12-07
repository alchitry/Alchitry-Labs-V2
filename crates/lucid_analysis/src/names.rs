pub fn is_lowercase_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
}

pub fn is_parameter_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|character| {
            character.is_ascii_uppercase() || character.is_ascii_digit() || character == '_'
        })
}

pub fn is_constant_name(name: &str) -> bool {
    is_parameter_name(name) && name.chars().any(|character| character.is_ascii_uppercase())
}

pub fn is_type_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|first| first.is_ascii_uppercase())
        && name.chars().any(|character| character.is_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::{is_constant_name, is_lowercase_name, is_parameter_name, is_type_name};

    #[test]
    fn naming_predicates_follow_lucid_case_patterns() {
        assert!(is_lowercase_name("moduleName"));
        assert!(!is_lowercase_name("ModuleName"));
        assert!(is_parameter_name("DATA_WIDTH_2"));
        assert!(!is_parameter_name("DataWidth"));
        assert!(is_constant_name("DATA_WIDTH"));
        assert!(!is_constant_name("123"));
        assert!(is_type_name("GlobalPins"));
        assert!(!is_type_name("GLOBAL_PINS"));
    }
}
