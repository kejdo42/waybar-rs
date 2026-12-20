// enum.hpp — string → enum parsing with ASCII capitalization.

use std::collections::BTreeMap;

use crate::util::string::capitalize;

pub fn parse_string_to_enum<T: Copy>(s: &str, enum_map: &BTreeMap<String, T>) -> Result<T, String> {
    let uppercase = capitalize(s);
    for (key, value) in enum_map {
        if capitalize(key) == uppercase {
            return Ok(*value);
        }
    }
    Err("Invalid string representation for enum".to_string())
}
