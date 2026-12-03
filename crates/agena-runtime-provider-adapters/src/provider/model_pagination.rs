//! Follow vendor model cursors on the configured endpoint, preserving its
//! origin and custom query parameters. Never follow response-provided URLs.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use agena_provider::ProviderErrorKind;
use serde_json::Value;
use url::Url;

use crate::ProviderError;

pub(crate) struct ModelPagination {
    endpoint: Url,
    cursor_param: Option<String>,
    seen_cursors: HashSet<(String, String)>,
    seen_pages: HashSet<u64>,
    seen_models: HashSet<String>,
    pages: usize,
}

impl ModelPagination {
    pub(crate) fn new(endpoint: &str) -> Result<Self, ProviderError> {
        Self::build(endpoint, None)
    }

    /// Configure the vendor's continuation query parameter for this endpoint.
    #[allow(dead_code)] // Adapter migrations use this constructor in Wave 2.
    pub(crate) fn with_cursor_param(
        endpoint: &str,
        parameter: &str,
    ) -> Result<Self, ProviderError> {
        let parameter = parameter.trim();
        if parameter.is_empty() {
            return Err(ProviderError::Config(
                "model discovery cursor parameter is empty".into(),
            ));
        }
        Self::build(endpoint, Some(parameter))
    }

    fn build(endpoint: &str, cursor_param: Option<&str>) -> Result<Self, ProviderError> {
        let endpoint = Url::parse(endpoint)
            .map_err(|_| ProviderError::Config("invalid model discovery endpoint".into()))?;
        let seen_cursors = endpoint
            .query_pairs()
            .filter(|(key, value)| {
                !value.is_empty()
                    && cursor_param.map_or_else(
                        || matches!(key.as_ref(), "after" | "after_id" | "pageToken"),
                        |parameter| key == parameter,
                    )
            })
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        Ok(Self {
            endpoint,
            cursor_param: cursor_param.map(str::to_owned),
            seen_cursors,
            seen_pages: HashSet::new(),
            seen_models: HashSet::new(),
            pages: 0,
        })
    }

    /// Compatibility entry point for adapters that still consume a read-only page.
    pub(crate) fn next(&mut self, page: &Value) -> Result<Option<String>, ProviderError> {
        self.pages += 1;
        if let Some(models) = page_models(page) {
            let mut ids = models.iter().filter_map(model_id).collect::<Vec<_>>();
            ids.sort_unstable();
            ids.dedup();
            if !ids.is_empty() {
                let mut fingerprint = DefaultHasher::new();
                ids.hash(&mut fingerprint);
                if !self.seen_pages.insert(fingerprint.finish()) {
                    return Err(malformed("model discovery repeated a page of models"));
                }
            }
        }
        let has_more = page
            .get("has_more")
            .map(|value| {
                value
                    .as_bool()
                    .ok_or_else(|| malformed("model discovery has_more must be a boolean"))
            })
            .transpose()?
            .unwrap_or(false);
        let page_token = string_field(page, "nextPageToken", false)?;
        let last_id = string_field(page, "last_id", !has_more)?;
        let cursor = if let Some(token) = page_token {
            Some(("pageToken", token))
        } else if has_more {
            let id = last_id
                .or_else(|| {
                    page_models(page)
                        .and_then(|models| models.last())
                        .and_then(model_id)
                })
                .ok_or_else(|| malformed("model discovery has_more without a continuation ID"))?;
            let parameter = if page.get("first_id").is_some()
                || self
                    .endpoint
                    .query_pairs()
                    .any(|(key, _)| key == "after_id")
            {
                "after_id"
            } else {
                "after"
            };
            Some((parameter, id))
        } else {
            None
        };
        let Some((parameter, cursor)) = cursor else {
            return Ok(None);
        };
        if self.pages >= 100 {
            return Err(malformed("model discovery exceeded 100 pages"));
        }
        let parameter = self.cursor_param.as_deref().unwrap_or(parameter);
        if !self
            .seen_cursors
            .insert((parameter.to_owned(), cursor.to_owned()))
        {
            return Err(malformed("model discovery repeated a pagination cursor"));
        }
        let mut next = self.endpoint.clone();
        let query = next
            .query_pairs()
            .filter(|(key, _)| key != parameter)
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        next.set_query(None);
        next.query_pairs_mut()
            .extend_pairs(query)
            .append_pair(parameter, cursor);
        Ok(Some(next.into()))
    }

    /// Validate the continuation before removing duplicates. A cursor may be
    /// derived from the last raw model even when that model is already known.
    #[allow(dead_code)] // Kept alongside next for adapters migrating their decoders.
    pub(crate) fn next_page(&mut self, page: &mut Value) -> Result<Option<String>, ProviderError> {
        let next = self.next(page)?;
        let models = match page {
            Value::Array(models) => Some(models),
            Value::Object(fields) => {
                let field = if fields.contains_key("data") {
                    "data"
                } else {
                    "models"
                };
                fields.get_mut(field).and_then(Value::as_array_mut)
            }
            _ => None,
        };
        if let Some(models) = models {
            models.retain(|model| {
                model_id(model).is_none_or(|id| self.seen_models.insert(id.to_owned()))
            });
        }
        Ok(next)
    }
}

fn string_field<'a>(
    page: &'a Value,
    field: &str,
    optional_null: bool,
) -> Result<Option<&'a str>, ProviderError> {
    let Some(value) = page
        .get(field)
        .filter(|value| !optional_null || !value.is_null())
    else {
        return Ok(None);
    };
    value
        .as_str()
        .map(|cursor| (!cursor.trim().is_empty()).then_some(cursor))
        .ok_or_else(|| malformed("model discovery continuation cursor must be a string"))
}

fn page_models(page: &Value) -> Option<&Vec<Value>> {
    page.as_array()
        .or_else(|| page.get("data").and_then(Value::as_array))
        .or_else(|| page.get("models").and_then(Value::as_array))
}

fn model_id(model: &Value) -> Option<&str> {
    model
        .get("id")
        .or_else(|| model.get("name"))
        .and_then(Value::as_str)
        .map(|id| id.trim().trim_start_matches("models/"))
        .filter(|id| !id.is_empty())
}

fn malformed(message: &str) -> ProviderError {
    ProviderError::classified(
        "discovery",
        ProviderErrorKind::MalformedResponse,
        message,
        false,
    )
}

/// Continuations generated from the first response stay on its route even if
/// the auth method resolves a new endpoint before the next request.
pub(crate) fn continuation(endpoint: String, page: Option<&str>) -> Result<String, ProviderError> {
    let Some(page) = page else {
        return Ok(endpoint);
    };
    let parse = |value: &str| {
        Url::parse(value)
            .map_err(|_| ProviderError::Config("invalid model discovery endpoint".into()))
    };
    let first = parse(&endpoint)?;
    let page = parse(page)?;
    if !super::utils::same_provider_origin(&first, &page) || first.path() != page.path() {
        return Err(ProviderError::Config(
            "model discovery endpoint changed during pagination".into(),
        ));
    }
    Ok(page.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn vendor_cursors_preserve_custom_endpoint_and_never_change_origin() {
        let mut pagination =
            ModelPagination::new("https://gateway.example/custom/models?tenant=a").unwrap();
        let next = pagination
            .next(&json!({"has_more":true,"last_id":"model/second?x=1"}))
            .unwrap()
            .unwrap();
        let next = Url::parse(&next).unwrap();
        assert_eq!(next.host_str(), Some("gateway.example"));
        assert_eq!(next.path(), "/custom/models");
        assert!(next.query_pairs().any(|(k, v)| k == "tenant" && v == "a"));
        assert!(
            next.query_pairs()
                .any(|(k, v)| k == "after" && v == "model/second?x=1")
        );
        assert!(
            pagination
                .next(&json!({"has_more":true,"last_id":"model/second?x=1"}))
                .is_err()
        );
        assert!(
            pagination
                .next(&json!({"has_more":true,"data":[]}))
                .is_err()
        );
    }

    #[test]
    fn seeds_custom_cursors_deduplicates_models_and_rejects_bad_continuations() {
        let mut pagination = ModelPagination::with_cursor_param(
            "https://gateway.example/models?after_id=initial&tenant=t",
            "after_id",
        )
        .unwrap();
        assert!(pagination.next(&json!({"has_more":"true"})).is_err());
        assert!(
            pagination
                .next(&json!({"has_more":true,"last_id":"initial"}))
                .is_err()
        );
        let mut page =
            json!({"data":[{"id":"x"},{"id":"x"},{"id":"y"}],"has_more":true,"last_id":"new"});
        let url = pagination.next_page(&mut page).unwrap().unwrap();
        assert_eq!(page["data"].as_array().unwrap().len(), 2);
        assert!(url.contains("after_id=new"));
        let mut next = json!({"data":[{"id":"y"},{"id":"z"}],"has_more":false});
        assert!(pagination.next_page(&mut next).unwrap().is_none());
        assert_eq!(next["data"], json!([{"id":"z"}]));
        assert!(
            pagination
                .next(&json!({"data":[{"id":"z"},{"id":"y"}]}))
                .is_err()
        );
    }

    #[test]
    fn google_tokens_and_unpaginated_responses_are_supported() {
        let mut pagination =
            ModelPagination::new("https://gateway.example/models?pageToken=old").unwrap();
        let next = pagination
            .next(&json!({"nextPageToken":"new token"}))
            .unwrap()
            .unwrap();
        let next = Url::parse(&next).unwrap();
        assert_eq!(
            next.query_pairs()
                .filter(|(k, _)| k == "pageToken")
                .collect::<Vec<_>>(),
            vec![("pageToken".into(), "new token".into())]
        );
        assert!(pagination.next(&json!({"models":[]})).unwrap().is_none());
        assert!(pagination.next(&json!([])).unwrap().is_none());
    }
}
