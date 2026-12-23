use axum::{
    body::Bytes,
    extract::{FromRequest, Request},
    http::{HeaderMap, StatusCode, header},
};
use serde_json::{Map, Value};

use super::error::ApiError;

/// A request body as fields to look up. A request with no body, or with a content type that
/// is neither JSON nor a form, has no fields, so the handler says which one is missing.
pub struct Fields(Value);

impl Fields {
    /// The field as text, untrimmed. A number or boolean is accepted as its text; an object,
    /// an array or null is not text.
    pub fn text(&self, key: &str) -> Option<String> {
        match self.0.get(key)? {
            Value::String(text) => Some(text.clone()),
            Value::Bool(value) => Some(value.to_string()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }

    /// The field as trimmed text, or None when it is missing or blank.
    pub fn filled(&self, key: &str) -> Option<String> {
        self.text(key).map(|text| text.trim().to_owned()).filter(|text| !text.is_empty())
    }

    /// Whether the caller sent the field at all, even as null or blank.
    pub fn has(&self, key: &str) -> bool {
        self.0.get(key).is_some()
    }
}

impl<S: Send + Sync> FromRequest<S> for Fields {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        let content_type = content_type(request.headers());
        let bytes = Bytes::from_request(request, state).await.map_err(|err| match err.status() {
            StatusCode::PAYLOAD_TOO_LARGE => {
                ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "request entity too large")
            }
            status => ApiError::new(status, "The request body could not be read"),
        })?;
        parse(&content_type, &bytes).map(Fields)
    }
}

fn content_type(headers: &HeaderMap) -> String {
    let value = headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).unwrap_or("");
    value.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

fn parse(content_type: &str, bytes: &[u8]) -> Result<Value, ApiError> {
    let empty = Value::Object(Map::new());
    match content_type {
        _ if bytes.is_empty() => Ok(empty),
        "application/json" => match serde_json::from_slice(bytes) {
            Ok(value @ (Value::Object(_) | Value::Array(_))) => Ok(value),
            Ok(_) => Err(ApiError::bad_request("The request body must be a JSON object")),
            Err(err) => Err(ApiError::bad_request(format!("The request body is not valid JSON: {err}"))),
        },
        "application/x-www-form-urlencoded" => {
            let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(bytes)
                .map_err(|_| ApiError::bad_request("The request body is not a valid form"))?;
            Ok(pairs.into_iter().map(|(key, value)| (key, Value::String(value))).collect())
        }
        _ => Ok(empty),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(body: &str) -> Fields {
        Fields(parse("application/json", body.as_bytes()).unwrap())
    }

    #[test]
    fn fields_are_scalars_and_blank_is_missing() {
        let fields = json(r#"{"a":" x ","n":42,"blank":"  ","null":null,"list":["x"]}"#);
        assert_eq!(fields.filled("a").as_deref(), Some("x"));
        assert_eq!(fields.text("a").as_deref(), Some(" x "));
        assert_eq!(fields.filled("n").as_deref(), Some("42"));
        assert_eq!(fields.filled("blank"), None);
        assert_eq!(fields.filled("list"), None);
        assert!(fields.has("null") && !fields.has("missing"));
    }

    #[test]
    fn bodies_that_are_not_objects() {
        assert!(parse("application/json", b"{bad").is_err());
        assert!(parse("application/json", b"\"text\"").is_err());
        assert_eq!(json("").text("a"), None);
        assert_eq!(json("[]").text("a"), None);
        let form = Fields(parse("application/x-www-form-urlencoded", b"a=1+2").unwrap());
        assert_eq!(form.text("a").as_deref(), Some("1 2"));
    }
}
