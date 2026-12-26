#pragma once

#include <charconv>
#include <cstdint>
#include <string>
#include <string_view>

// ---------------------------------------------------------------------------
// PayloadConfig — shared feature-flag contract between AetherCore and
// AetherPayload.
//
// AetherCore publishes a LaunchConfig into `Local\AetherPayloadCfg_<pid>`
// before injecting AetherPayload.dll into a game process. AetherPayload reads
// it on attach, mirrors the resolved values into its own process environment
// so PayloadPropagator grandchildren inherit the same feature set race-free,
// and activates ONLY the requested modules (e.g. achievements without EOS).
//
// Pure header: zero Windows headers required so unit tests run standalone.
// ---------------------------------------------------------------------------
namespace ac::payloadcfg {

inline constexpr std::uint32_t kFeatureNone = 0u;
inline constexpr std::uint32_t kFeatureEos = 1u << 0;
inline constexpr std::uint32_t kFeatureAchievements = 1u << 1;
inline constexpr std::uint32_t kFeatureKnownMask = kFeatureEos | kFeatureAchievements;

inline constexpr std::uint32_t kPayloadConfigMagic = 0x41455448u; // "AETH"
inline constexpr std::uint32_t kPayloadConfigVersion = 1u;

inline constexpr const wchar_t* kAchievementPipeName = L"\\\\.\\pipe\\AetherAchievementBridge";
inline constexpr const wchar_t* kEnvFeatures = L"AETHER_PAYLOAD_FEATURES";
inline constexpr const wchar_t* kEnvAppId = L"AETHER_PAYLOAD_APPID";

struct LaunchConfig {
    std::uint32_t magic = kPayloadConfigMagic;
    std::uint32_t version = kPayloadConfigVersion;
    std::uint32_t appId = 0;
    std::uint32_t features = kFeatureNone;
};

struct ResolvedConfig {
    LaunchConfig config;
    const char* source = "default"; // "shm" | "env" | "default"
};

inline std::wstring ConfigMappingName(std::uint32_t pid) { return L"Local\\AetherPayloadCfg_" + std::to_wstring(pid); }

inline bool IsValidConfig(const LaunchConfig& cfg) noexcept {
    return cfg.magic == kPayloadConfigMagic && cfg.version == kPayloadConfigVersion;
}

inline std::string FormatFeatures(std::uint32_t features) {
    std::string out;
    if ((features & kFeatureEos) != 0u)
        out += "eos";
    if ((features & kFeatureAchievements) != 0u) {
        if (!out.empty())
            out += ",";
        out += "achievements";
    }
    return out.empty() ? "none" : out;
}

inline std::uint32_t ParseFeatures(std::string_view text) {
    auto trim = [](std::string_view s) {
        while (!s.empty() && (s.front() == ' ' || s.front() == '\t' || s.front() == '\r' || s.front() == '\n'))
            s.remove_prefix(1);
        while (!s.empty() && (s.back() == ' ' || s.back() == '\t' || s.back() == '\r' || s.back() == '\n'))
            s.remove_suffix(1);
        return s;
    };

    const std::string_view trimmed = trim(text);
    if (trimmed.empty() || trimmed == "none")
        return kFeatureNone;

    // Accept numeric bitmask form (e.g. "3").
    std::uint32_t numeric = 0;
    const auto [end, ec] = std::from_chars(trimmed.data(), trimmed.data() + trimmed.size(), numeric);
    if (ec == std::errc{} && end == trimmed.data() + trimmed.size())
        return numeric & kFeatureKnownMask;

    std::uint32_t mask = kFeatureNone;
    std::size_t pos = 0;
    while (pos < trimmed.size()) {
        const std::size_t comma = trimmed.find(',', pos);
        const std::string_view token =
            trim(comma == std::string_view::npos ? trimmed.substr(pos) : trimmed.substr(pos, comma - pos));
        if (token == "eos")
            mask |= kFeatureEos;
        else if (token == "achievements")
            mask |= kFeatureAchievements;
        if (comma == std::string_view::npos)
            break;
        pos = comma + 1;
    }
    return mask;
}

// Resolves effective payload config with explicit precedence:
//   1. Per-PID shared memory mapping written by AetherCore (when valid)
//   2. Inherited process environment variables (set for PayloadPropagator children)
//   3. Legacy fallback: EOS only (preserves behavior when launched without config)
inline ResolvedConfig ResolveConfig(bool hasMapping, const LaunchConfig& mapped, bool hasEnvFeatures,
                                    std::uint32_t envFeatures, std::uint32_t envAppId) noexcept {
    if (hasMapping && IsValidConfig(mapped)) {
        LaunchConfig clean = mapped;
        clean.features &= kFeatureKnownMask;
        return ResolvedConfig{clean, "shm"};
    }
    if (hasEnvFeatures) {
        LaunchConfig fromEnv{};
        fromEnv.appId = envAppId;
        fromEnv.features = envFeatures & kFeatureKnownMask;
        return ResolvedConfig{fromEnv, "env"};
    }
    LaunchConfig fallback{};
    fallback.appId = envAppId;
    fallback.features = kFeatureEos;
    return ResolvedConfig{fallback, "default"};
}

// Selects which AetherPayload modules to arm for a game launch.
//   * EOS runs ONLY for AetherOnline managed launches.
//   * Achievements hook runs ONLY for managed cracked games that are NOT
//     owned by a foreign OnlineFix/UCO2 crack (which Level 2 watcher covers).
inline std::uint32_t ComputePayloadFeatures(bool isAetherOnline, bool isManagedDepot, bool isForeignOnlineCrack,
                                            bool isCrackedDll) noexcept {
    std::uint32_t features = kFeatureNone;
    if (isAetherOnline && isManagedDepot)
        features |= kFeatureEos;
    if (isManagedDepot && !isForeignOnlineCrack && isCrackedDll)
        features |= kFeatureAchievements;
    return features;
}

} // namespace ac::payloadcfg
