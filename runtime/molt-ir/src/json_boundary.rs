use serde_json::Value as JsonValue;

pub type JsonObject = serde_json::Map<String, JsonValue>;

pub fn expect_object<'a>(value: &'a JsonValue, ctx: &str) -> Result<&'a JsonObject, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{ctx} must be a JSON object"))
}

pub fn required_string(obj: &JsonObject, key: &str, ctx: &str) -> Result<String, String> {
    obj.get(key)
        .ok_or_else(|| format!("{ctx}.{key} is required"))?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{ctx}.{key} must be a string"))
}

pub fn optional_string(obj: &JsonObject, key: &str, ctx: &str) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .map(|text| Some(text.to_owned()))
            .ok_or_else(|| format!("{ctx}.{key} must be a string")),
    }
}

pub fn optional_bool(obj: &JsonObject, key: &str, ctx: &str) -> Result<Option<bool>, String> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => value
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("{ctx}.{key} must be a bool")),
    }
}

#[cfg(test)]
mod float_roundtrip_regression {
    use crate::OpIR;
    use serde_json::Value as JsonValue;

    const HARD_FLOAT_CASES: &[(&str, u64)] = &[
        ("0.9999999999999999", 0x3fef_ffff_ffff_ffff),
        ("123456789012345.67", 0x42dc_1221_8377_de6b),
        ("2.2250738585072011e-308", 0x000f_ffff_ffff_ffff),
        ("0.1", 0x3fb9_9999_9999_999a),
    ];

    #[test]
    fn serde_json_from_str_parses_hard_float_literals_exactly() {
        for &(text, want_bits) in HARD_FLOAT_CASES {
            let parsed: f64 = serde_json::from_str(text).expect("parse f64 literal");
            assert_eq!(
                parsed.to_bits(),
                want_bits,
                "serde_json::from_str({text}) = {parsed:?} bits=0x{:016x}, want 0x{want_bits:016x}",
                parsed.to_bits()
            );
        }
    }

    #[test]
    fn typed_op_reads_const_float_f_value_exactly() {
        for &(text, want_bits) in HARD_FLOAT_CASES {
            let obj_text = format!("{{\"kind\":\"const_float\",\"f_value\":{text}}}");
            let value: JsonValue =
                serde_json::from_str(&obj_text).expect("parse const_float object");
            let f_value = serde_json::from_value::<OpIR>(value)
                .expect("typed float transport")
                .cold()
                .f_value
                .expect("f_value present");
            assert_eq!(
                f_value.to_bits(),
                want_bits,
                "OpIR(f_value:{text}) = {f_value:?} bits=0x{:016x}, want 0x{want_bits:016x}",
                f_value.to_bits()
            );
        }
    }
}
