#include "cases.h"

#include "hooks/steamui/CdpDiscovery.h"

void StoreCdpTest() {
    using namespace ac::steamui::cdp;

    // --remote-debugging-port parsing
    CHECK_EQ(ParseRemoteDebuggingPort("steamwebhelper.exe --remote-debugging-port=8080 --lang=en"),
             static_cast<std::uint16_t>(8080));
    CHECK_EQ(ParseRemoteDebuggingPort("\"C:\\Program Files\\Steam\\steamwebhelper.exe\" --remote-debugging-port=42067"),
             static_cast<std::uint16_t>(42067));
    CHECK_EQ(ParseRemoteDebuggingPort("steamwebhelper.exe --remote-debugging-port 9222 --foo"),
             static_cast<std::uint16_t>(9222));
    CHECK_EQ(ParseRemoteDebuggingPort("steamwebhelper.exe --remote-debugging-port=0"), static_cast<std::uint16_t>(0));
    CHECK_EQ(ParseRemoteDebuggingPort("steamwebhelper.exe --remote-debugging-port=70000"),
             static_cast<std::uint16_t>(0));
    CHECK_EQ(ParseRemoteDebuggingPort("steamwebhelper.exe --no-sandbox"), static_cast<std::uint16_t>(0));

    // Store URL app ID extraction (strict host validation)
    CHECK_EQ(ExtractStoreAppId("https://store.steampowered.com/app/730/CounterStrike_2/"), 730u);
    CHECK_EQ(ExtractStoreAppId("https://STORE.STEAMPOWERED.COM/app/1091500?snr=1_4_4"), 1091500u);
    CHECK_EQ(ExtractStoreAppId("http://store.steampowered.com/app/620#reviews"), 620u);
    CHECK_EQ(ExtractStoreAppId("https://store.steampowered.com/app/440"), 440u);
    CHECK_EQ(ExtractStoreAppId("https://store.steampowered.com/"), 0u);
    CHECK_EQ(ExtractStoreAppId("https://store.steampowered.com/app/0/Invalid/"), 0u);
    CHECK_EQ(ExtractStoreAppId("https://store.steampowered.com/app/abc/"), 0u);
    CHECK_EQ(ExtractStoreAppId("https://evil.example/store.steampowered.com/app/730/"), 0u);
    CHECK_EQ(ExtractStoreAppId("https://store.steampowered.com.evil.example/app/730/"), 0u);

    // /json/version webSocketDebuggerUrl extraction
    {
        const std::string json =
            R"({"Browser":"Chrome/126.0","webSocketDebuggerUrl":"ws://127.0.0.1:8080/devtools/browser/abc-123"})";
        CHECK_EQ(ParseCdpBrowserWsUrl(json), std::string("ws://127.0.0.1:8080/devtools/browser/abc-123"));
    }
    {
        const std::string escaped = R"({"webSocketDebuggerUrl":"ws:\/\/localhost:9222\/devtools\/browser\/xyz"})";
        CHECK_EQ(ParseCdpBrowserWsUrl(escaped), std::string("ws://localhost:9222/devtools/browser/xyz"));
    }
    // Reject non-loopback URLs
    CHECK_EQ(ParseCdpBrowserWsUrl(R"({"webSocketDebuggerUrl":"ws://192.168.1.5:8080/devtools/browser/x"})"),
             std::string());
    CHECK_EQ(ParseCdpBrowserWsUrl(R"({"Browser":"Chrome"})"), std::string());

    // WebSocket URL splitting
    {
        WsUrlParts parts;
        CHECK(ParseWsUrl("ws://127.0.0.1:8080/devtools/browser/abc-123", parts));
        CHECK_EQ(parts.host, std::string("127.0.0.1"));
        CHECK_EQ(parts.port, static_cast<std::uint16_t>(8080));
        CHECK_EQ(parts.path, std::string("/devtools/browser/abc-123"));
    }
    {
        WsUrlParts parts;
        CHECK(!ParseWsUrl("https://127.0.0.1:8080/foo", parts));
        CHECK(!ParseWsUrl("ws://127.0.0.1/no-port", parts));
        CHECK(!ParseWsUrl("ws://127.0.0.1:0/zero-port", parts));
    }
}
