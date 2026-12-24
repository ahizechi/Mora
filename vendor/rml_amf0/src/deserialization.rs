//! This module contains functionality to deserialize values from bytes
//! that were encoded via the AMF0 specification
//! (http://wwwimages.adobe.com/content/dam/Adobe/en/devnet/amf/pdf/amf0-file-format-specification.pdf)

use byteorder::{BigEndian, ReadBytesExt};
use errors::Amf0DeserializationError;
use markers;
use std::collections::HashMap;
use std::io::{self, Read};
use Amf0Value;

struct ObjectProperty {
    label: String,
    value: Amf0Value,
}

const MAX_BYTES: usize = 1024 * 1024;
const MAX_VALUES: usize = 8192;
const MAX_DEPTH: usize = 32;

struct Decoder<R> {
    source: R,
    bytes_left: usize,
    values_left: usize,
}

impl<R: Read> Read for Decoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.bytes_left == 0 && !buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "AMF0 byte budget exceeded",
            ));
        }
        let limit = buf.len().min(self.bytes_left);
        let read = self.source.read(&mut buf[..limit])?;
        self.bytes_left -= read;
        Ok(read)
    }
}

/// Turns any readable byte stream and converts it into an array of AMF0 values
pub fn deserialize<R: Read>(bytes: &mut R) -> Result<Vec<Amf0Value>, Amf0DeserializationError> {
    let mut decoder = Decoder {
        source: bytes,
        bytes_left: MAX_BYTES,
        values_left: MAX_VALUES,
    };
    let mut results = vec![];
    while let Some(value) = read_next_value(&mut decoder, 0)? {
        results.push(value);
    }
    Ok(results)
}

fn read_next_value<R: Read>(
    bytes: &mut Decoder<R>,
    depth: usize,
) -> Result<Option<Amf0Value>, Amf0DeserializationError> {
    if depth > MAX_DEPTH {
        return Err(Amf0DeserializationError::BudgetExceeded);
    }
    let mut buffer = [0];
    if bytes.read(&mut buffer)? == 0 || buffer[0] == markers::OBJECT_END_MARKER {
        return Ok(None);
    }
    bytes.values_left = bytes
        .values_left
        .checked_sub(1)
        .ok_or(Amf0DeserializationError::BudgetExceeded)?;

    match buffer[0] {
        markers::BOOLEAN_MARKER => parse_bool(bytes).map(Some),
        markers::NULL_MARKER => parse_null().map(Some),
        markers::UNDEFINED_MARKER => parse_undefined().map(Some),
        markers::NUMBER_MARKER => parse_number(bytes).map(Some),
        markers::OBJECT_MARKER => parse_object(bytes, depth + 1).map(Some),
        markers::ECMA_ARRAY_MARKER => parse_ecma_array(bytes, depth + 1).map(Some),
        markers::STRING_MARKER => parse_string(bytes).map(Some),
        markers::STRICT_ARRAY_MARKER => parse_strict_array(bytes, depth + 1).map(Some),
        marker => Err(Amf0DeserializationError::UnknownMarker { marker }),
    }
}

fn parse_number<R: Read>(bytes: &mut R) -> Result<Amf0Value, Amf0DeserializationError> {
    let number = bytes.read_f64::<BigEndian>()?;
    let value = Amf0Value::Number(number);

    Ok(value)
}

fn parse_null() -> Result<Amf0Value, Amf0DeserializationError> {
    Ok(Amf0Value::Null)
}

fn parse_undefined() -> Result<Amf0Value, Amf0DeserializationError> {
    Ok(Amf0Value::Undefined)
}

fn parse_bool<R: Read>(bytes: &mut R) -> Result<Amf0Value, Amf0DeserializationError> {
    let value = bytes.read_u8()?;

    if value == 1 {
        Ok(Amf0Value::Boolean(true))
    } else {
        Ok(Amf0Value::Boolean(false))
    }
}

fn parse_string<R: Read>(bytes: &mut R) -> Result<Amf0Value, Amf0DeserializationError> {
    let length = bytes.read_u16::<BigEndian>()?;
    let mut buffer: Vec<u8> = vec![0_u8; length as usize];
    bytes.read_exact(&mut buffer)?;

    let value = String::from_utf8(buffer)?;
    Ok(Amf0Value::Utf8String(value))
}

fn parse_object<R: Read>(
    bytes: &mut Decoder<R>,
    depth: usize,
) -> Result<Amf0Value, Amf0DeserializationError> {
    let mut properties = HashMap::new();

    loop {
        match parse_object_property(bytes, depth)? {
            Some(property) => properties.insert(property.label, property.value),
            None => break,
        };
    }

    let deserialized_value = Amf0Value::Object(properties);
    Ok(deserialized_value)
}

fn parse_ecma_array<R: Read>(
    bytes: &mut Decoder<R>,
    depth: usize,
) -> Result<Amf0Value, Amf0DeserializationError> {
    // ECMA entries use string keys and an object terminator. Consume that terminator
    // even when the advertised count differs; Decoder budgets bound actual entries,
    // so the untrusted count never controls allocation or how much input is consumed.
    let _associative_count = bytes.read_u32::<BigEndian>()?;
    parse_object(bytes, depth)
}

fn parse_strict_array<R: Read>(
    bytes: &mut Decoder<R>,
    depth: usize,
) -> Result<Amf0Value, Amf0DeserializationError> {
    let count = bytes.read_u32::<BigEndian>()? as usize;
    if count > bytes.values_left {
        return Err(Amf0DeserializationError::BudgetExceeded);
    }
    let mut values = Vec::new();
    for _ in 0..count {
        values.push(read_next_value(bytes, depth)?.ok_or(Amf0DeserializationError::UnexpectedEof)?);
    }

    Ok(Amf0Value::StrictArray(values))
}

fn parse_object_property<R: Read>(
    bytes: &mut Decoder<R>,
    depth: usize,
) -> Result<Option<ObjectProperty>, Amf0DeserializationError> {
    let label_length = bytes.read_u16::<BigEndian>()?;
    if label_length == 0 {
        // Next byte should be the end of object marker.  We need to read this
        // to make sure we progress the current position.
        let byte = bytes.read_u8()?;
        if byte != markers::OBJECT_END_MARKER {
            return Err(Amf0DeserializationError::UnexpectedEmptyObjectPropertyName);
        }

        return Ok(None);
    }

    let mut label_buffer = vec![0; label_length as usize];
    bytes.read_exact(&mut label_buffer)?;

    let label = String::from_utf8(label_buffer)?;

    match read_next_value(bytes, depth)? {
        None => Err(Amf0DeserializationError::UnexpectedEof),
        Some(property_value) => Ok(Some(ObjectProperty {
            label,
            value: property_value,
        })),
    }
}

// unit: the vendored AMF0 crate's own bounds tests, kept with its patched source.
#[cfg(test)]
mod tests {
    #[test]
    fn ecma_count_cannot_replace_the_terminator_or_consume_the_next_value() {
        let encoded = vec![8, 255, 255, 255, 255, 0, 1, b'a', 1, 1, 0, 0, 9, 1, 0];
        let length = encoded.len();
        let mut input = std::io::Cursor::new(encoded);
        let expected = vec![
            super::Amf0Value::Object([("a".into(), super::Amf0Value::Boolean(true))].iter().cloned().collect()),
            super::Amf0Value::Boolean(false),
        ];
        assert_eq!(super::deserialize(&mut input).unwrap(), expected);
        assert_eq!(input.position(), length as u64);
    }

    use super::super::Amf0Value;
    use super::deserialize;
    use byteorder::{BigEndian, WriteBytesExt};
    use markers;
    use std::collections::HashMap;
    use std::io::Cursor;

    #[test]
    fn the_decoder_reports_an_exhausted_budget_without_reading_an_object() {
        let data = [markers::NULL_MARKER];
        let mut decoder = super::Decoder {
            source: Cursor::new(data),
            bytes_left: data.len(),
            values_left: 0,
        };
        let value = super::read_next_value(&mut decoder, 0);
        assert!(matches!(
            value,
            Err(super::Amf0DeserializationError::BudgetExceeded)
        ));
    }

    #[test]
    fn public_decode_accepts_the_value_limit_and_refuses_the_next_value() {
        let mut exact = Cursor::new(vec![markers::NULL_MARKER; 8192]);
        assert_eq!(deserialize(&mut exact).unwrap(), vec![Amf0Value::Null; 8192]);
        let mut excess = Cursor::new(vec![markers::NULL_MARKER; 8193]);
        assert!(matches!(deserialize(&mut excess), Err(super::Amf0DeserializationError::BudgetExceeded)));
        assert_eq!(deserialize(&mut Cursor::new([markers::BOOLEAN_MARKER, 1])).unwrap(), vec![Amf0Value::Boolean(true)]);
    }

    #[test]
    fn public_decode_bounds_nested_containers_without_poisoning_the_next_message() {
        let nested = |depth: usize| {
            let mut bytes = Vec::new();
            for _ in 0..depth {
                bytes.extend_from_slice(&[markers::STRICT_ARRAY_MARKER, 0, 0, 0, 1]);
            }
            bytes.push(markers::NULL_MARKER);
            bytes
        };
        let mut value = deserialize(&mut Cursor::new(nested(32))).unwrap().remove(0);
        for _ in 0..32 {
            let Amf0Value::StrictArray(mut items) = value else { panic!("each admitted container must survive decoding") };
            assert_eq!(items.len(), 1);
            value = items.remove(0);
        }
        assert_eq!(value, Amf0Value::Null);
        assert!(matches!(deserialize(&mut Cursor::new(nested(33))), Err(super::Amf0DeserializationError::BudgetExceeded)));
        assert_eq!(deserialize(&mut Cursor::new([markers::NULL_MARKER])).unwrap(), vec![Amf0Value::Null]);
    }

    #[test]
    fn advertised_array_counts_cannot_allocate_past_the_shared_value_budget() {
        let array = |count: u32, values: usize| {
            let mut bytes = vec![markers::STRICT_ARRAY_MARKER];
            bytes.write_u32::<BigEndian>(count).unwrap();
            bytes.extend(std::iter::repeat_n(markers::NULL_MARKER, values));
            bytes
        };
        assert_eq!(deserialize(&mut Cursor::new(array(8191, 8191))).unwrap(),
            vec![Amf0Value::StrictArray(vec![Amf0Value::Null; 8191])]);
        for advertised in [8192, u32::MAX] {
            let mut input = Cursor::new(array(advertised, 0));
            assert!(matches!(deserialize(&mut input), Err(super::Amf0DeserializationError::BudgetExceeded)));
            assert_eq!(input.position(), 5, "reject the advertised count before attempting its contents");
        }
    }

    #[test]
    fn oversized_strings_stop_at_the_message_byte_budget() {
        let mut bytes = Vec::new();
        for _ in 0..17 {
            bytes.extend_from_slice(&[markers::STRING_MARKER, 0xff, 0xff]);
            bytes.extend(std::iter::repeat_n(b'x', 65535));
        }
        let mut input = Cursor::new(bytes);
        assert!(deserialize(&mut input).is_err());
        assert!(input.position() <= 1024 * 1024, "a rejected message cannot read beyond its byte allowance");
        assert_eq!(deserialize(&mut Cursor::new([markers::STRING_MARKER, 0, 1, b'y'])).unwrap(),
            vec![Amf0Value::Utf8String("y".into())]);
    }

    #[test]
    fn short_reads_preserve_utf8_and_truncated_strings_are_errors() {
        struct OneByte(Cursor<Vec<u8>>);
        impl std::io::Read for OneByte {
            fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
                let length = output.len().min(1);
                std::io::Read::read(&mut self.0, &mut output[..length])
            }
        }
        let mut bytes = vec![markers::STRING_MARKER, 0, 11];
        bytes.extend_from_slice("世界 👋".as_bytes());
        assert_eq!(deserialize(&mut OneByte(Cursor::new(bytes.clone()))).unwrap(),
            vec![Amf0Value::Utf8String("世界 👋".into())]);
        bytes.pop();
        assert!(deserialize(&mut OneByte(Cursor::new(bytes))).is_err());
    }

    #[test]
    fn can_deserialize_strict_array() {
        let mut vector = vec![];
        vector.push(markers::STRICT_ARRAY_MARKER);
        vector.write_u32::<BigEndian>(2).unwrap();
        vector.push(markers::NUMBER_MARKER);
        vector.write_f64::<BigEndian>(1.0).unwrap();
        vector.push(markers::NUMBER_MARKER);
        vector.write_f64::<BigEndian>(2.0).unwrap();

        let mut input = Cursor::new(vector);
        let result = deserialize(&mut input).unwrap();

        let mut array = Vec::new();

        array.push(Amf0Value::Number(1.0));
        array.push(Amf0Value::Number(2.0));

        let expected = vec![Amf0Value::StrictArray(array)];
        assert_eq!(result, expected);
    }

    #[test]
    fn can_deserialize_number() {
        let number: f64 = 332.0;

        let mut vector = vec![];
        vector.write_u8(markers::NUMBER_MARKER).unwrap();
        vector.write_f64::<BigEndian>(number).unwrap();

        let mut input = Cursor::new(vector);
        let result = deserialize(&mut input).unwrap();

        let expected = vec![Amf0Value::Number(number)];
        assert_eq!(result, expected);
    }

    #[test]
    fn can_deserialize_true_boolean() {
        let mut vector = vec![];
        vector.write_u8(markers::BOOLEAN_MARKER).unwrap();
        vector.write_u8(1).unwrap();

        let mut input = Cursor::new(vector);
        let result = deserialize(&mut input).unwrap();

        let expected = vec![Amf0Value::Boolean(true)];
        assert_eq!(result, expected);
    }

    #[test]
    fn can_deserialize_false_boolean() {
        let mut vector = vec![];
        vector.write_u8(markers::BOOLEAN_MARKER).unwrap();
        vector.write_u8(0).unwrap();

        let mut input = Cursor::new(vector);
        let result = deserialize(&mut input).unwrap();

        let expected = vec![Amf0Value::Boolean(false)];
        assert_eq!(result, expected);
    }

    #[test]
    fn can_deserialize_string() {
        let value = "test";

        let mut vector = vec![];
        vector.write_u8(markers::STRING_MARKER).unwrap();
        vector.write_u16::<BigEndian>(value.len() as u16).unwrap();
        vector.extend(value.as_bytes());

        let mut input = Cursor::new(vector);
        let result = deserialize(&mut input).unwrap();

        let expected = vec![Amf0Value::Utf8String(value.to_string())];
        assert_eq!(result, expected);
    }

    #[test]
    fn can_deserialize_null() {
        let mut vector = vec![];
        vector.write_u8(markers::NULL_MARKER).unwrap();

        let mut input = Cursor::new(vector);
        let result = deserialize(&mut input).unwrap();

        let expected = vec![Amf0Value::Null];
        assert_eq!(result, expected);
    }

    #[test]
    fn can_deserialize_object() {
        const NUMBER: f64 = 332.0;

        let mut vector = vec![];
        vector.push(markers::OBJECT_MARKER);
        vector.write_u16::<BigEndian>(4).unwrap();
        vector.extend("test".as_bytes());
        vector.push(markers::NUMBER_MARKER);
        vector.write_f64::<BigEndian>(NUMBER).unwrap();
        vector
            .write_u16::<BigEndian>(markers::UTF_8_EMPTY_MARKER)
            .unwrap();
        vector.push(markers::OBJECT_END_MARKER);

        let mut input = Cursor::new(vector);
        let result = deserialize(&mut input).unwrap();

        let mut properties = HashMap::new();
        properties.insert("test".to_string(), Amf0Value::Number(NUMBER));

        let expected = vec![Amf0Value::Object(properties)];
        assert_eq!(result, expected);
    }

    #[test]
    fn can_deserialize_emca_array() {
        let mut vector = vec![];
        vector.push(markers::ECMA_ARRAY_MARKER);
        vector.write_u32::<BigEndian>(2).unwrap();
        vector.write_u16::<BigEndian>(5).unwrap();
        vector.extend("test1".as_bytes());
        vector.push(markers::NUMBER_MARKER);
        vector.write_f64::<BigEndian>(1.0).unwrap();
        vector.write_u16::<BigEndian>(5).unwrap();
        vector.extend("test2".as_bytes());
        vector.write_u8(markers::STRING_MARKER).unwrap();
        vector.write_u16::<BigEndian>(6).unwrap();
        vector.extend("second".as_bytes());
        vector
            .write_u16::<BigEndian>(markers::UTF_8_EMPTY_MARKER)
            .unwrap();
        vector.push(markers::OBJECT_END_MARKER);

        let mut input = Cursor::new(vector);
        let result = deserialize(&mut input).unwrap();

        let mut properties = HashMap::new();
        properties.insert("test1".to_string(), Amf0Value::Number(1.0));
        properties.insert(
            "test2".to_string(),
            Amf0Value::Utf8String("second".to_string()),
        );

        let expected = vec![Amf0Value::Object(properties)];
        assert_eq!(result, expected);
    }

    #[test]
    fn can_deserialize_undefined() {
        let mut vector = vec![];
        vector.write_u8(markers::UNDEFINED_MARKER).unwrap();

        let mut input = Cursor::new(vector);
        let result = deserialize(&mut input).unwrap();

        let expected = vec![Amf0Value::Undefined];
        assert_eq!(result, expected);
    }
}
