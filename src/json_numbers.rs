//! Integer-valued JSON numbers accepted by the bounded public action schemas.
use serde::{Deserialize, Deserializer, de::Error};
use serde_json::Value;

pub(crate) fn unsigned(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        // Keep floating representations within the exactly representable integer
        // range. Every public action bound is much smaller than this limit.
        value
            .as_f64()
            .filter(|number| {
                number.is_finite()
                    && *number >= 0.0
                    && *number <= 9_007_199_254_740_991.0
                    && number.fract() == 0.0
            })
            .map(|number| number as u64)
    })
}

pub(crate) fn deserialize_unsigned<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<u64, D::Error> {
    unsigned(&Value::deserialize(deserializer)?)
        .ok_or_else(|| D::Error::custom("expected a nonnegative integer-valued JSON number"))
}

// i128 holds the entire serde_json signed/unsigned integer range without rounding.
pub(crate) fn integer(value: &Value) -> Option<i128> {
    value
        .as_i64()
        .map(i128::from)
        .or_else(|| value.as_u64().map(i128::from))
        .or_else(|| {
            value
                .as_f64()
                .filter(|number| {
                    number.is_finite()
                        && number.abs() <= 9_007_199_254_740_991.0
                        && number.fract() == 0.0
                })
                .map(|number| number as i128)
        })
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn signed_integer_conversion_preserves_exact_bounds_and_rejects_fractional_or_ambiguous_values()
    {
        for (value, expected) in [
            (json!(-128), -128),
            (json!(-128.0), -128),
            (json!(-0.0), 0),
            (json!(i64::MIN), i128::from(i64::MIN)),
            (json!(u64::MAX), i128::from(u64::MAX)),
        ] {
            assert_eq!(integer(&value), Some(expected));
        }
        for value in [
            json!(-0.1),
            json!(-9_007_199_254_740_992.0),
            json!(9_007_199_254_740_992.0),
            json!("-1"),
            json!(true),
            Value::Null,
        ] {
            assert_eq!(integer(&value), None);
        }
        assert_eq!(unsigned(&json!(-1)), None);
    }
}
