pub fn default_app_name(app: &str) -> &str {
    let trimmed = app.trim().trim_matches('/');
    if trimmed.is_empty() {
        "live"
    } else {
        trimmed
    }
}

pub fn resolve_stream_id(app: &str, stream_name: &str) -> Option<String> {
    let normalized = stream_name.trim().trim_start_matches('/');
    if !valid_stream_path(normalized) {
        return None;
    }
    if normalized.contains('/') {
        Some(normalized.to_string())
    } else {
        let stream_id = format!("{}/{}", default_app_name(app), normalized);
        valid_stream_path(&stream_id).then_some(stream_id)
    }
}

fn valid_stream_path(path: &str) -> bool {
    if path.is_empty() || path.contains('\\') || path.chars().any(char::is_control) {
        return false;
    }

    path.split('/').all(|part| {
        let trimmed = part.trim();
        !trimmed.is_empty() && trimmed != "." && trimmed != ".."
    })
}

#[test]
fn test_default_app_name() {
    // 正常情况
    assert_eq!(default_app_name("live"), "live");
    assert_eq!(default_app_name("myapp"), "myapp");

    // 前后空白
    assert_eq!(default_app_name("  live  "), "live");
    assert_eq!(default_app_name("\tapp\n"), "app");

    // 前后斜杠
    assert_eq!(default_app_name("/live"), "live");
    assert_eq!(default_app_name("live/"), "live");
    assert_eq!(default_app_name("/live/"), "live");

    // 多个斜杠
    assert_eq!(default_app_name("///app///"), "app");

    // 空白 + 斜杠混合
    assert_eq!(default_app_name("  /app/  "), "app");

    // 只有斜杠或空白 -> 返回 "live"
    assert_eq!(default_app_name(""), "live");
    assert_eq!(default_app_name("   "), "live");
    assert_eq!(default_app_name("/"), "live");
    assert_eq!(default_app_name("///"), "live");
    assert_eq!(default_app_name(" / "), "live"); // trim 后为 "/", trim_matches('/') 后为空

    // 中间有空格（保留）
    assert_eq!(default_app_name("my app"), "my app");
    assert_eq!(default_app_name("  my app  "), "my app");

    // 中间有斜杠（保留）
    assert_eq!(default_app_name("a/b/c"), "a/b/c");
    assert_eq!(default_app_name("/a/b/c/"), "a/b/c");
}

#[test]
fn test_resolve_stream_id() {
    // ---------- 应返回 None 的情况 ----------
    assert_eq!(resolve_stream_id("any", ""), None);
    assert_eq!(resolve_stream_id("any", "   "), None);
    assert_eq!(resolve_stream_id("any", "/"), None);
    assert_eq!(resolve_stream_id("any", "///"), None);
    assert_eq!(resolve_stream_id("any", " / "), None);
    assert_eq!(resolve_stream_id("any", "/  "), None);
    assert_eq!(resolve_stream_id("any", "a/b/c/"), None);
    assert_eq!(resolve_stream_id("any", "a//b"), None);
    assert_eq!(resolve_stream_id("any", "a/../b"), None);
    assert_eq!(resolve_stream_id("any", "a/./b"), None);
    assert_eq!(resolve_stream_id("any", "a\\b"), None);
    assert_eq!(resolve_stream_id("any", "a/\n/b"), None);

    // ---------- stream_name 包含 '/' -> 直接返回（去掉开头斜杠） ----------
    // 普通包含斜杠
    assert_eq!(
        resolve_stream_id("ignore", "a/b/c"),
        Some("a/b/c".to_string())
    );
    assert_eq!(
        resolve_stream_id("ignore", "/a/b/c"),
        Some("a/b/c".to_string())
    );
    assert_eq!(
        resolve_stream_id("ignore", "///a/b/c"),
        Some("a/b/c".to_string())
    );
    // 前后空白 + 斜杠
    assert_eq!(
        resolve_stream_id("ignore", "  /a/b/c  "),
        Some("a/b/c".to_string())
    );

    // ---------- stream_name 不含 '/' -> 拼接 app_name 和 stream_name ----------
    // 普通情况
    assert_eq!(
        resolve_stream_id("live", "stream"),
        Some("live/stream".to_string())
    );
    assert_eq!(
        resolve_stream_id("myapp", "stream"),
        Some("myapp/stream".to_string())
    );

    // app 经过 default_app_name 处理
    assert_eq!(
        resolve_stream_id("", "stream"),
        Some("live/stream".to_string())
    ); // 空 app -> "live"
    assert_eq!(
        resolve_stream_id("  /app/  ", "stream"),
        Some("app/stream".to_string())
    );
    assert_eq!(
        resolve_stream_id("///", "stream"),
        Some("live/stream".to_string())
    ); // app 全斜杠 -> "live"

    // stream_name 有前导斜杠和空白（但去掉后不含 '/'）
    assert_eq!(
        resolve_stream_id("live", "/stream"),
        Some("live/stream".to_string())
    );
    assert_eq!(
        resolve_stream_id("live", "  /stream  "),
        Some("live/stream".to_string())
    );
    assert_eq!(
        resolve_stream_id("live", "///stream"),
        Some("live/stream".to_string())
    );

    // stream_name 包含空格（不含斜杠）-> 保留空格
    assert_eq!(
        resolve_stream_id("live", "my stream"),
        Some("live/my stream".to_string())
    );
    assert_eq!(
        resolve_stream_id("live", "  /my stream  "),
        Some("live/my stream".to_string())
    );

    // app 也会参与最终 stream id 校验
    assert_eq!(resolve_stream_id("bad//app", "stream"), None);
    assert_eq!(resolve_stream_id("bad/../app", "stream"), None);
}
