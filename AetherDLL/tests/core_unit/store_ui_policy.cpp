#include "cases.h"

#include "hooks/steamui/StoreButtonScript.h"
#include "hooks/steamui/StoreUiPolicy.h"

void StoreUiPolicyTest() {
    using namespace ac::steamui::store;

    // English button labels
    CHECK_EQ(std::string(ButtonLabel(ButtonState::Idle)), std::string("Add"));
    CHECK_EQ(std::string(ButtonLabel(ButtonState::Adding)), std::string("Adding..."));
    CHECK_EQ(std::string(ButtonLabel(ButtonState::Added)), std::string("Added"));
    CHECK_EQ(std::string(ButtonLabel(ButtonState::Failed)), std::string("Add"));

    // State machine transitions & duplicate/stale-generation guards
    {
        StoreAddStateMachine sm;

        // Fresh unowned app -> Idle ("Add")
        auto s0 = sm.QueryStatus(730, false);
        CHECK_EQ(static_cast<int>(s0.state), static_cast<int>(ButtonState::Idle));

        // Invalid appId rejected
        auto bad = sm.RequestAdd(0, false);
        CHECK_EQ(static_cast<int>(bad.action), static_cast<int>(AddAction::InvalidAppId));

        // Already in library -> AlreadyAdded, no job started
        auto owned = sm.RequestAdd(440, true);
        CHECK_EQ(static_cast<int>(owned.action), static_cast<int>(AddAction::AlreadyAdded));
        CHECK_EQ(static_cast<int>(owned.snapshot.state), static_cast<int>(ButtonState::Added));

        // First add click -> StartJob with generation > 0
        auto d1 = sm.RequestAdd(730, false);
        CHECK_EQ(static_cast<int>(d1.action), static_cast<int>(AddAction::StartJob));
        CHECK(d1.generation > 0);
        CHECK_EQ(static_cast<int>(d1.snapshot.state), static_cast<int>(ButtonState::Adding));

        // Duplicate click while in flight -> AlreadyAdding
        auto dup = sm.RequestAdd(730, false);
        CHECK_EQ(static_cast<int>(dup.action), static_cast<int>(AddAction::AlreadyAdding));
        CHECK_EQ(dup.generation, d1.generation);

        // QueryStatus while in flight preserves Adding even though inLibrary is still false
        auto during = sm.QueryStatus(730, false);
        CHECK_EQ(static_cast<int>(during.state), static_cast<int>(ButtonState::Adding));

        // Stale generation progress is ignored
        CHECK(!sm.OnJobProgress(730, d1.generation + 99, "hubcap", "stale").has_value());

        // Matching generation progress updates message & source
        auto prog = sm.OnJobProgress(730, d1.generation, "hubcap", "Adding via Hubcap...");
        CHECK(prog.has_value());
        CHECK_EQ(prog->source, std::string("hubcap"));
        CHECK_EQ(prog->message, std::string("Adding via Hubcap..."));

        // Failure transitions to Failed and allows retry with a new generation
        auto fail = sm.OnJobFinished(730, d1.generation, false, "hubcap", "No key");
        CHECK(fail.has_value());
        CHECK_EQ(static_cast<int>(fail->state), static_cast<int>(ButtonState::Failed));
        CHECK_EQ(fail->message, std::string("No key"));

        // Retry starts a new generation
        auto d2 = sm.RequestAdd(730, false);
        CHECK_EQ(static_cast<int>(d2.action), static_cast<int>(AddAction::StartJob));
        CHECK(d2.generation > d1.generation);

        // Stale completion from d1 is ignored
        CHECK(!sm.OnJobFinished(730, d1.generation, true, "hubcap", "old").has_value());

        // Completion from d2 transitions to Added
        auto ok = sm.OnJobFinished(730, d2.generation, true, "hubcap", "Done");
        CHECK(ok.has_value());
        CHECK_EQ(static_cast<int>(ok->state), static_cast<int>(ButtonState::Added));

        // QueryStatus reports Added once in library
        auto after = sm.QueryStatus(730, true);
        CHECK_EQ(static_cast<int>(after.state), static_cast<int>(ButtonState::Added));

        // Removing the game from the library flips Added back to Idle ("Add")
        auto removed = sm.QueryStatus(730, false);
        CHECK_EQ(static_cast<int>(removed.state), static_cast<int>(ButtonState::Idle));
        CHECK_EQ(std::string(ButtonLabel(removed.state)), std::string("Add"));

        // ReconcileLibrary drops stale Added entries while preserving in-flight Adding jobs
        auto d3 = sm.RequestAdd(810, false);
        CHECK_EQ(static_cast<int>(d3.action), static_cast<int>(AddAction::StartJob));
        auto d4 = sm.RequestAdd(820, false);
        CHECK(sm.OnJobFinished(820, d4.generation, true, "ryuu", "Done").has_value());
        sm.ReconcileLibrary([](std::uint32_t) { return false; });
        CHECK_EQ(static_cast<int>(sm.QueryStatus(810, false).state), static_cast<int>(ButtonState::Adding));
        CHECK_EQ(static_cast<int>(sm.QueryStatus(820, false).state), static_cast<int>(ButtonState::Idle));
    }

    // Sidecar launch planning
    {
        CHECK(!PlanSidecarAddLaunch(0, "C:\\Apps\\AetherDesk\\AetherData").shouldLaunch);
        CHECK(!PlanSidecarAddLaunch(730, "").shouldLaunch);
        CHECK(!PlanSidecarAddLaunch(730, "AetherData").shouldLaunch);

        const auto plan = PlanSidecarAddLaunch(730, "C:\\Apps\\AetherDesk\\AetherData\\");
        CHECK(plan.shouldLaunch);
        CHECK_EQ(plan.exePath, std::string("C:\\Apps\\AetherDesk\\AetherDesk.exe"));
        CHECK_EQ(plan.commandLine, std::string("\"C:\\Apps\\AetherDesk\\AetherDesk.exe\" --sidecar-add 730"));
    }

    // Sidecar NDJSON event parsing
    {
        SidecarEvent ev;
        CHECK(ParseSidecarEventLine(
            R"({"kind":"phase","app_id":730,"phase":"downloading","source":"hubcap","message":"Adding via Hubcap..."})",
            ev));
        CHECK(!ev.isDone);
        CHECK_EQ(ev.appId, 730u);
        CHECK_EQ(ev.phase, std::string("downloading"));
        CHECK_EQ(ev.source, std::string("hubcap"));
        CHECK_EQ(ev.message, std::string("Adding via Hubcap..."));
    }
    {
        SidecarEvent ev;
        CHECK(ParseSidecarEventLine(
            R"({"kind":"done","app_id":730,"ok":true,"source":"luatools","message":"Successfully completed"})", ev));
        CHECK(ev.isDone);
        CHECK(ev.ok);
        CHECK_EQ(ev.appId, 730u);
        CHECK_EQ(ev.source, std::string("luatools"));
    }
    {
        SidecarEvent ev;
        CHECK(ParseSidecarEventLine(
            R"({"kind":"done","app_id":730,"ok":false,"source":null,"message":"No \"provider\" configured"})", ev));
        CHECK(ev.isDone);
        CHECK(!ev.ok);
        CHECK_EQ(ev.source, std::string());
        CHECK_EQ(ev.message, std::string("No \"provider\" configured"));
    }
    {
        SidecarEvent ev;
        CHECK(!ParseSidecarEventLine("not json", ev));
    }

    // Binding request parsing
    {
        BindingRequest req;
        CHECK(ParseBindingRequest(R"({"op":"status","appId":730})", req));
        CHECK_EQ(static_cast<int>(req.op), static_cast<int>(BindingOp::Status));
        CHECK_EQ(req.appId, 730u);

        CHECK(ParseBindingRequest(R"({"op":"add","appId":1091500})", req));
        CHECK_EQ(static_cast<int>(req.op), static_cast<int>(BindingOp::Add));
        CHECK_EQ(req.appId, 1091500u);

        CHECK(!ParseBindingRequest(R"({"op":"unknown","appId":730})", req));
        CHECK(!ParseBindingRequest(R"({"op":"add","appId":0})", req));
    }

    // Outbound UI event JSON serialization
    {
        AppUiSnapshot snap;
        snap.appId = 730;
        snap.state = ButtonState::Adding;
        snap.source = "hubcap";
        snap.message = "Adding \"game\"";
        const std::string json = BuildStoreEventJson(snap);
        CHECK(json.find("\"appId\":730") != std::string::npos);
        CHECK(json.find("\"state\":\"adding\"") != std::string::npos);
        CHECK(json.find("\"label\":\"Adding...\"") != std::string::npos);
        CHECK(json.find("\"message\":\"Adding \\\"game\\\"\"") != std::string::npos);
    }

    // Targeted CDP attach policy: never attach to Steam internal UI or non-store pages
    {
        CHECK(!ShouldAttachToStoreTarget("page", "https://steamloopback.host/index.html?IN_CLIENT=true", false));
        CHECK(!ShouldAttachToStoreTarget("page", "about:blank?createflags=100667394", false));
        CHECK(!ShouldAttachToStoreTarget("page", "data:text/html,%3Cbody%3E%3C%2Fbody%3E", false));
        CHECK(!ShouldAttachToStoreTarget("page", "https://store.steampowered.com/", false));
        CHECK(!ShouldAttachToStoreTarget("iframe", "https://store.steampowered.com/app/730/CounterStrike_2/", false));
        CHECK(!ShouldAttachToStoreTarget("service_worker", "https://store.steampowered.com/app/730/", false));
        CHECK(!ShouldAttachToStoreTarget("page", "https://store.steampowered.com/app/730/CounterStrike_2/", true));
        CHECK(ShouldAttachToStoreTarget("page", "https://store.steampowered.com/app/730/CounterStrike_2/", false));
    }

    // CDP waitingForDebugger & error response parsing
    {
        CHECK(ShouldResumeWaitingDebugger(
            R"({"method":"Target.attachedToTarget","params":{"sessionId":"S1","waitingForDebugger":true}})"));
        CHECK(!ShouldResumeWaitingDebugger(
            R"({"method":"Target.attachedToTarget","params":{"sessionId":"S1","waitingForDebugger":false}})"));
        CHECK(!ShouldResumeWaitingDebugger(R"({"method":"Target.attachedToTarget","params":{"sessionId":"S1"}})"));

        std::string errMsg;
        CHECK(ParseCdpErrorSummary(
            R"({"id":2,"error":{"code":-32601,"message":"'Target.setAutoAttach' wasn't found"}})", errMsg));
        CHECK(errMsg.find("Target.setAutoAttach") != std::string::npos);

        errMsg.clear();
        CHECK(!ParseCdpErrorSummary(R"({"id":2,"result":{}})", errMsg));
        CHECK(!ParseCdpErrorSummary(R"({"method":"Target.targetCreated","params":{}})", errMsg));
    }

    // Store button script invariants: safe at NewDocument (before documentElement),
    // idempotent re-mount on navigation/bfcache, and matches Community Hub height.
    {
        CHECK(kStoreButtonJs.find("__aetherStoreMount") != std::string_view::npos);
        CHECK(kStoreButtonJs.find("observer.observe(document,") != std::string_view::npos);
        CHECK(kStoreButtonJs.find("DOMContentLoaded") != std::string_view::npos);
        CHECK(kStoreButtonJs.find("pageshow") != std::string_view::npos);
        CHECK(kStoreButtonJs.find("getBoundingClientRect") != std::string_view::npos);
    }
}
