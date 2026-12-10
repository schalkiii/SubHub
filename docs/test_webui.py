import json
import os
import re
import sys
import urllib.parse
import urllib.request

from playwright.sync_api import expect, sync_playwright

# Windows 控制台默认 GBK，脚本输出含中文/符号会 UnicodeEncodeError。
sys.stdout.reconfigure(encoding="utf-8", errors="replace")
sys.stderr.reconfigure(encoding="utf-8", errors="replace")

if os.environ.get("SUBHUB_TEST_ALLOW") != "1":
    raise SystemExit(
        "Refusing to run: set SUBHUB_TEST_ALLOW=1 and SUBHUB_TEST_BASE "
        "to an isolated local test server."
    )
BASE = os.environ.get("SUBHUB_TEST_BASE", "").rstrip("/")
parsed_base = urllib.parse.urlsplit(BASE)
if parsed_base.scheme != "http" or parsed_base.hostname not in {
    "127.0.0.1",
    "localhost",
    "::1",
}:
    raise SystemExit("SUBHUB_TEST_BASE must be a local HTTP test address.")


def check_test_server():
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    request = urllib.request.Request(
        f"{BASE}/api/health", headers={"X-SubHub-Request": "1"}
    )
    with opener.open(request, timeout=10) as response:
        health = json.load(response)
    assert health.get("test_mode") is True, (
        "Refusing to run: target server must set SUBHUB_TEST_MODE=1."
    )
    assert health.get("status") == "ok", health


def record_console_error(message, errors):
    if message.type == "error":
        errors.append(f"console error: {message.text}")


def record_page_error(error, errors):
    errors.append(f"pageerror: {error}")


def record_request(request, errors, conditional):
    path = urllib.parse.urlsplit(request.url).path
    if path.startswith("/api/"):
        if request.headers.get("x-subhub-request") != "1":
            errors.append(f"missing X-SubHub-Request: {request.url}")
        if (
            path in {"/api/dashboard", "/api/proxies"}
            and request.headers.get("if-none-match")
        ):
            conditional.append(path)


def open_view(page, view, heading):
    navigation = page.locator(f'.nav-item[data-view="{view}"]')
    expect(navigation).to_be_visible()
    expect(navigation).to_be_enabled()
    navigation.click()
    panel = page.locator(f"#view-{view}")
    expect(panel).to_be_visible()
    expect(panel).to_have_class(re.compile(r"\bactive\b"))
    expect(panel.locator("h1")).to_have_text(heading)


def run_smoke(errors, conditional):
    browser_path = os.environ.get("SUBHUB_TEST_BROWSER") or None
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(
            headless=True, executable_path=browser_path
        )
        try:
            page = browser.new_page()
            page.on(
                "console",
                lambda message: record_console_error(message, errors),
            )
            page.on(
                "pageerror", lambda error: record_page_error(error, errors)
            )
            page.on(
                "request",
                lambda request: record_request(request, errors, conditional),
            )
            with page.expect_response(
                lambda response: response.url == f"{BASE}/api/settings"
            ) as settings_info:
                page.goto(BASE + "/", wait_until="domcontentloaded")
            settings_response = settings_info.value
            assert settings_response.ok, settings_response.status
            settings = settings_response.json()
            expect(page.locator("#status")).to_contain_text("已连接")

            open_view(page, "dashboard", "仪表盘")
            expect(page.locator("#dash-cards")).to_be_visible()
            open_view(page, "subscriptions", "订阅管理")
            expect(page.locator("#sub-list-manage")).to_be_visible()
            open_view(page, "nodes", "节点列表")
            expect(page.locator("#nodes-table")).to_be_visible()
            open_view(page, "settings", "设置")
            expect(page.locator("#use-proxy")).to_be_attached()
            token_status = (
                "（token 已配置）"
                if settings["has_github_token"]
                else "（尚未配置 token）"
            )
            expect(page.locator("#github-save-result")).to_have_text(
                token_status
            )

            # 第二轮轮询必须带 If-None-Match；服务端返回 304 后页面仍要正常。
            page.evaluate("Promise.all([loadDashboard(), loadNodes()])")
            page.wait_for_timeout(800)
            assert conditional, (
                "WebUI did not send If-None-Match for dashboard/proxies"
            )
        finally:
            browser.close()


def main():
    check_test_server()
    errors = []
    conditional = []
    try:
        run_smoke(errors, conditional)
    except Exception:
        if errors:
            print("\n".join(errors), file=sys.stderr)
        raise
    if errors:
        raise AssertionError("\n".join(errors))
    print(f"WEBUI SMOKE PASSED (conditional requests: {len(conditional)})")


if __name__ == "__main__":
    main()
