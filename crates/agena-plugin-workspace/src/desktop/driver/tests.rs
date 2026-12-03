use super::*;
use crate::desktop::{MouseButton, ScrollDirection};

const WINDOW_ID: u64 = 9_007_199_254_740_993;

fn listed_window() -> Value {
    json!({
        "window_id": WINDOW_ID,
        "pid": 7,
        "app_name": "Fixture",
        "title": "Example\nwindow",
        "bounds": {"x":-40, "y":0, "width":800, "height":600},
        "is_on_screen": true
    })
}

fn settings() -> DesktopSettings {
    DesktopSettings {
        allowed_applications: vec!["Fixture".into()],
        allow_input: true,
    }
}

fn permitted_window() -> Window {
    serde_json::from_value::<DriverWindow>(listed_window())
        .unwrap()
        .permitted(&settings())
        .unwrap()
}

fn snapshot(window: &Window) -> CallToolResult {
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(400, 300)
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    let content = ContentBlock::Image(ImageContent::new(
        STANDARD.encode(bytes.into_inner()),
        "image/png",
    ));
    serde_json::from_value(json!({
        "content":[content],
        "structuredContent":{
            "window_id":window.id, "pid":window.pid, "coordinate_frame":"window",
            "screenshot_frame_valid":true,
            "window_bounds":{"width":window.width,"height":window.height}
        }
    }))
    .unwrap()
}

#[test]
fn requires_the_exact_application_and_a_visible_window_identity() {
    let window = permitted_window();
    assert_eq!(window.id, WINDOW_ID);
    assert_eq!(window.title, "Examplewindow");
    assert!(serde_json::to_value(window).unwrap().get("id").is_none());

    for (field, value) in [
        ("app_name", json!("Fixture Prefix")),
        ("pid", Value::Null),
        ("window_id", json!(0)),
        ("is_on_screen", json!(false)),
    ] {
        let mut row = listed_window();
        row[field] = value;
        let window: DriverWindow = serde_json::from_value(row).unwrap();
        assert!(window.permitted(&settings()).is_none(), "accepted {field}");
    }
}

#[test]
fn verifies_screenshot_scope_before_scaling_pointer_actions() {
    let window = permitted_window();
    let result = snapshot(&window);
    let image = window_image(&window, result.clone()).unwrap();
    assert_eq!((image.frame.width, image.frame.height), (400, 300));
    for (field, value) in [
        ("pid", json!(8)),
        ("window_id", json!(WINDOW_ID - 1)),
        ("coordinate_frame", json!("desktop")),
        ("coordinate_frame", json!("unrecognized")),
        ("coordinate_frame", json!(true)),
        ("screenshot_frame_valid", json!(false)),
        ("screenshot_frame_valid", json!("true")),
        ("window_bounds", json!(null)),
        ("window_bounds", json!({"width":800})),
        ("window_bounds", json!({"width":799,"height":600})),
    ] {
        let mut mismatched = result.clone();
        mismatched.structured_content.as_mut().unwrap()[field] = value;
        assert!(
            window_image(&window, mismatched).is_err(),
            "accepted {field}"
        );
    }

    for field in [
        "coordinate_frame",
        "screenshot_frame_valid",
        "window_bounds",
    ] {
        let mut missing = result.clone();
        missing
            .structured_content
            .as_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert!(
            window_image(&window, missing).is_err(),
            "accepted missing {field}"
        );
    }

    let (tool, mut args, point) = action_request(
        &window,
        Action::Click {
            x: 799,
            y: 599,
            button: MouseButton::Right,
        },
    )
    .unwrap();
    let (x, y) = point.unwrap();
    apply_point(&window, &image.frame, &mut args, x, y);
    assert_eq!(tool, "click");
    assert_eq!(
        args,
        json!({
            "pid":7,"window_id":WINDOW_ID,"scope":"window","delivery_mode":"foreground",
            "x":399,"y":299,"coordinate_frame":"window","button":"right"
        })
    );

    let (tool, mut args, point) = action_request(
        &window,
        Action::Scroll {
            x: 400,
            y: 300,
            direction: ScrollDirection::Down,
            steps: 2,
        },
    )
    .unwrap();
    let (x, y) = point.unwrap();
    apply_point(&window, &image.frame, &mut args, x, y);
    assert_eq!(tool, "scroll");
    assert_eq!(args["amount"], 2);
    assert_eq!(args["by"], "line");
    assert_eq!(args["x"], 200);
    assert_eq!(args["y"], 150);
}

#[test]
fn geometry_verification_and_action_validation_require_no_image() {
    let window = permitted_window();
    let mut response = snapshot(&window);
    response.content.clear();
    let state = response.structured_content.as_mut().unwrap();
    state["screenshot_width"] = json!(400);
    state["screenshot_height"] = json!(300);
    let frame = geometry_frame(&window, &response).unwrap();
    assert_eq!((frame.width, frame.height), (400, 300));
    assert!(frame.capture_id.is_none());
    assert!(window_image(&window, response).is_err());

    let error = action_request(
        &window,
        Action::Scroll {
            x: 10,
            y: 10,
            direction: ScrollDirection::Down,
            steps: 0,
        },
    )
    .unwrap_err();
    assert_eq!(error.kind, PluginErrorKind::InvalidParams);
}

#[tokio::test]
async fn startup_stderr_is_drained_but_only_a_bounded_prefix_is_kept() {
    let bytes = vec![b'a'; STDERR_BYTES * 3];
    let captured = Arc::new(Mutex::new(Vec::new()));
    capture_stderr(bytes.as_slice(), captured.clone()).await;
    let mut failure = unavailable("Could not start Cua Driver.");
    add_stderr(&mut failure, &captured);
    assert_eq!(
        failure.diagnostic.data.unwrap()["driver_stderr"]
            .as_str()
            .unwrap()
            .len(),
        STDERR_BYTES
    );
    assert!(!failure.failure.user.fallback.contains("aaaa"));
}

#[test]
fn post_dispatch_deadline_has_unknown_outcome_and_verify_guidance() {
    assert_eq!(deadline_error(false).kind, PluginErrorKind::Timeout);
    let error = deadline_error(true);
    assert_eq!(error.failure.code.as_str(), "tool.remote_effect_unknown");
    assert!(
        error
            .failure
            .user
            .fallback
            .contains("Verify the window state")
    );
}
