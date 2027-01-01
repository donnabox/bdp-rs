use serde_json::Value;
pub fn same_state(a: &Value, b: &Value) -> bool {
    // Compare the decimals a reader would see, not the nearest binary
    // integer. Both admission paths reject lossy input before this point.
    bdp_jsonpatch::json_equal_by(a, b, |x, y| {
        use bdp_primitives::decimal;
        decimal(&x.to_string())
            .zip(decimal(&y.to_string()))
            .is_some_and(|(left, right)| left == right)
    })
}
