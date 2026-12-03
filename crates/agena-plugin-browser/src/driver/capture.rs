use agena_plugin_host::{PluginError, sdk::Result as SdkResult};
use serde_json::Value;
use tokio::sync::Semaphore;

pub(crate) static CAPTURE_SLOTS: Semaphore = Semaphore::const_new(6);
const MAX_DIMENSION: f64 = 8192.0;
const MAX_PIXELS: f64 = 16_000_000.0;

pub(crate) fn capture_dimensions(metrics: &Value, full_page: bool) -> SdkResult<(u32, u32)> {
    let (css, pixels, width, height) = if full_page {
        ("cssContentSize", "contentSize", "width", "height")
    } else {
        (
            "cssVisualViewport",
            "visualViewport",
            "clientWidth",
            "clientHeight",
        )
    };
    let bounds = |kind| {
        Some((
            metrics[kind][width].as_f64()?,
            metrics[kind][height].as_f64()?,
        ))
    };
    let valid = |(width, height)| valid_pixels(width, height);
    let (width, height) = bounds(css)
        .filter(|&size| valid(size))
        .filter(|_| bounds(pixels).is_none_or(valid))
        .ok_or_else(|| {
            PluginError::invalid_params("Browser screenshot dimensions exceed the capture limit")
        })?;
    Ok((width.round() as u32, height.round() as u32))
}

pub(crate) fn valid_pixels(width: f64, height: f64) -> bool {
    (1.0..=MAX_DIMENSION).contains(&width)
        && (1.0..=MAX_DIMENSION).contains(&height)
        && width * height <= MAX_PIXELS
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn capture_preflights_both_document_and_device_pixels() {
        let metrics = json!({
            "cssVisualViewport": {"clientWidth": 800, "clientHeight": 600},
            "cssContentSize": {"width": 800, "height": 6000},
            "contentSize": {"width": 1600, "height": 12000},
        });
        assert_eq!(capture_dimensions(&metrics, false).unwrap(), (800, 600));
        assert!(capture_dimensions(&metrics, true).is_err());
        assert!(
            capture_dimensions(
                &json!({
                    "cssContentSize": {"width": 4096, "height": 4096},
                }),
                true
            )
            .is_err()
        );
    }
}
