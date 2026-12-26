#include "pch.h"
#include "hooks/wire/CrackEmuParsers.h"

#include <algorithm>
#include <cctype>
#include <charconv>
#include <cstdlib>
#include <unordered_map>

#include "utils/JsonWriter.h"

namespace ac::achieve::emu {
namespace {

std::string ToLowerAscii(std::string_view in) {
    std::string out(in);
    for (char& c : out)
        c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
    return out;
}

std::string_view Trim(std::string_view s) {
    while (!s.empty() && (s.front() == ' ' || s.front() == '\t' || s.front() == '\r' || s.front() == '\n'))
        s.remove_prefix(1);
    while (!s.empty() && (s.back() == ' ' || s.back() == '\t' || s.back() == '\r' || s.back() == '\n'))
        s.remove_suffix(1);
    return s;
}

void SkipWs(std::string_view s, std::size_t& pos) {
    while (pos < s.size() && (s[pos] == ' ' || s[pos] == '\t' || s[pos] == '\r' || s[pos] == '\n'))
        ++pos;
}

bool ReadJsonString(std::string_view s, std::size_t& pos, std::string& out) {
    SkipWs(s, pos);
    if (pos >= s.size() || s[pos] != '"')
        return false;
    ++pos;
    out.clear();
    while (pos < s.size()) {
        const char c = s[pos++];
        if (c == '"')
            return true;
        if (c == '\\') {
            if (pos >= s.size())
                return false;
            const char esc = s[pos++];
            switch (esc) {
            case '"':
                out.push_back('"');
                break;
            case '\\':
                out.push_back('\\');
                break;
            case '/':
                out.push_back('/');
                break;
            case 'n':
                out.push_back('\n');
                break;
            case 'r':
                out.push_back('\r');
                break;
            case 't':
                out.push_back('\t');
                break;
            default:
                out.push_back(esc);
                break;
            }
        } else {
            out.push_back(c);
        }
    }
    return false;
}

bool ReadJsonBool(std::string_view s, std::size_t& pos, bool& out) {
    SkipWs(s, pos);
    if (s.substr(pos, 4) == "true") {
        pos += 4;
        out = true;
        return true;
    }
    if (s.substr(pos, 5) == "false") {
        pos += 5;
        out = false;
        return true;
    }
    if (pos < s.size() && (s[pos] == '0' || s[pos] == '1')) {
        out = (s[pos] == '1');
        ++pos;
        return true;
    }
    return false;
}

bool ReadJsonNumber(std::string_view s, std::size_t& pos, double& out, bool& isFloat) {
    SkipWs(s, pos);
    if (pos >= s.size())
        return false;
    const std::size_t start = pos;
    if (s[pos] == '-')
        ++pos;
    bool hasDigits = false;
    isFloat = false;
    while (pos < s.size() && std::isdigit(static_cast<unsigned char>(s[pos]))) {
        hasDigits = true;
        ++pos;
    }
    if (pos < s.size() && s[pos] == '.') {
        isFloat = true;
        ++pos;
        while (pos < s.size() && std::isdigit(static_cast<unsigned char>(s[pos]))) {
            hasDigits = true;
            ++pos;
        }
    }
    if (pos < s.size() && (s[pos] == 'e' || s[pos] == 'E')) {
        isFloat = true;
        ++pos;
        if (pos < s.size() && (s[pos] == '+' || s[pos] == '-'))
            ++pos;
        while (pos < s.size() && std::isdigit(static_cast<unsigned char>(s[pos])))
            ++pos;
    }
    if (!hasDigits)
        return false;
    const std::string token(s.substr(start, pos - start));
    char* endPtr = nullptr;
    out = std::strtod(token.c_str(), &endPtr);
    return endPtr != token.c_str();
}

bool SkipJsonValue(std::string_view s, std::size_t& pos) {
    SkipWs(s, pos);
    if (pos >= s.size())
        return false;
    const char c = s[pos];
    if (c == '"') {
        std::string tmp;
        return ReadJsonString(s, pos, tmp);
    }
    if (c == '{' || c == '[') {
        const char open = c;
        const char close = (c == '{') ? '}' : ']';
        int depth = 0;
        bool inStr = false;
        while (pos < s.size()) {
            const char ch = s[pos++];
            if (inStr) {
                if (ch == '\\' && pos < s.size()) {
                    ++pos;
                } else if (ch == '"') {
                    inStr = false;
                }
            } else {
                if (ch == '"')
                    inStr = true;
                else if (ch == open)
                    ++depth;
                else if (ch == close) {
                    --depth;
                    if (depth == 0)
                        return true;
                }
            }
        }
        return false;
    }
    while (pos < s.size() && s[pos] != ',' && s[pos] != '}' && s[pos] != ']' && s[pos] != ' ' && s[pos] != '\t' &&
           s[pos] != '\r' && s[pos] != '\n') {
        ++pos;
    }
    return true;
}

void RecordUnlock(std::vector<ParsedUnlock>& unlocks, std::unordered_map<std::string, std::size_t>& index,
                  const std::string& name, std::uint32_t time) {
    if (name.empty())
        return;
    const auto it = index.find(name);
    if (it == index.end()) {
        index.emplace(name, unlocks.size());
        unlocks.push_back(ParsedUnlock{name, time});
        return;
    }
    std::uint32_t& existing = unlocks[it->second].unlockTime;
    if (time != 0u && (existing == 0u || time < existing))
        existing = time;
}

bool ParseUint32(std::string_view text, std::uint32_t& out) {
    const std::string_view t = Trim(text);
    if (t.empty())
        return false;
    const auto [end, ec] = std::from_chars(t.data(), t.data() + t.size(), out);
    return ec == std::errc{} && end == t.data() + t.size();
}

bool IsTruthyIni(std::string_view val) {
    const std::string low = ToLowerAscii(Trim(val));
    return low == "1" || low == "true" || low == "yes";
}

} // namespace

const char* CrackKindName(CrackKind kind) noexcept {
    switch (kind) {
    case CrackKind::None:
        return "none";
    case CrackKind::Goldberg:
        return "goldberg";
    case CrackKind::Rune:
        return "rune";
    case CrackKind::Codex:
        return "codex";
    case CrackKind::Empress:
        return "empress";
    case CrackKind::Tenoke:
        return "tenoke";
    case CrackKind::SmartSteamEmu:
        return "smartsteamemu";
    case CrackKind::OnlineFix:
        return "onlinefix";
    case CrackKind::UnknownEmu:
        return "unknown_emu";
    }
    return "unknown";
}

ParsedSave ParseGoldbergAchievementsJson(std::string_view json) {
    ParsedSave out;
    std::unordered_map<std::string, std::size_t> seen;
    std::size_t pos = 0;
    SkipWs(json, pos);
    if (pos >= json.size() || json[pos] != '{')
        return out;
    ++pos;

    while (pos < json.size()) {
        SkipWs(json, pos);
        if (pos >= json.size() || json[pos] == '}')
            break;
        if (json[pos] == ',') {
            ++pos;
            continue;
        }
        std::string achName;
        if (!ReadJsonString(json, pos, achName))
            break;
        SkipWs(json, pos);
        if (pos >= json.size() || json[pos] != ':')
            break;
        ++pos;
        SkipWs(json, pos);
        if (pos >= json.size() || json[pos] != '{') {
            if (!SkipJsonValue(json, pos))
                break;
            continue;
        }
        ++pos;

        bool earned = false;
        std::uint32_t earnedTime = 0;
        bool objectComplete = false;
        while (pos < json.size()) {
            SkipWs(json, pos);
            if (pos >= json.size())
                break;
            if (json[pos] == '}') {
                ++pos;
                objectComplete = true;
                break;
            }
            if (json[pos] == ',') {
                ++pos;
                continue;
            }
            std::string field;
            if (!ReadJsonString(json, pos, field))
                break;
            SkipWs(json, pos);
            if (pos >= json.size() || json[pos] != ':')
                break;
            ++pos;
            const std::string low = ToLowerAscii(field);
            if (low == "earned" || low == "achieved" || low == "unlocked") {
                bool b = false;
                if (!ReadJsonBool(json, pos, b))
                    break;
                earned = b;
            } else if (low == "earned_time" || low == "unlock_time" || low == "time") {
                double num = 0.0;
                bool isF = false;
                if (!ReadJsonNumber(json, pos, num, isF))
                    break;
                if (num > 0.0)
                    earnedTime = static_cast<std::uint32_t>(num);
            } else {
                if (!SkipJsonValue(json, pos))
                    break;
            }
        }
        if (!objectComplete)
            break;
        if (earned)
            RecordUnlock(out.unlocks, seen, achName, earnedTime);
    }
    return out;
}

ParsedSave ParseGoldbergStatsJson(std::string_view json) {
    ParsedSave out;
    std::size_t pos = 0;
    SkipWs(json, pos);
    if (pos >= json.size() || json[pos] != '{')
        return out;
    ++pos;

    while (pos < json.size()) {
        SkipWs(json, pos);
        if (pos >= json.size() || json[pos] == '}')
            break;
        if (json[pos] == ',') {
            ++pos;
            continue;
        }
        std::string statName;
        if (!ReadJsonString(json, pos, statName))
            break;
        SkipWs(json, pos);
        if (pos >= json.size() || json[pos] != ':')
            break;
        ++pos;
        SkipWs(json, pos);
        if (pos >= json.size())
            break;

        if (json[pos] == '{') {
            ++pos;
            bool haveVal = false;
            double val = 0.0;
            bool isF = false;
            bool complete = false;
            while (pos < json.size()) {
                SkipWs(json, pos);
                if (pos >= json.size())
                    break;
                if (json[pos] == '}') {
                    ++pos;
                    complete = true;
                    break;
                }
                if (json[pos] == ',') {
                    ++pos;
                    continue;
                }
                std::string field;
                if (!ReadJsonString(json, pos, field))
                    break;
                SkipWs(json, pos);
                if (pos >= json.size() || json[pos] != ':')
                    break;
                ++pos;
                if (ToLowerAscii(field) == "value") {
                    if (!ReadJsonNumber(json, pos, val, isF))
                        break;
                    haveVal = true;
                } else {
                    if (!SkipJsonValue(json, pos))
                        break;
                }
            }
            if (!complete)
                break;
            if (haveVal && !statName.empty())
                out.stats.push_back(ParsedStat{statName, static_cast<float>(val), isF});
        } else {
            double val = 0.0;
            bool isF = false;
            if (ReadJsonNumber(json, pos, val, isF)) {
                if (!statName.empty())
                    out.stats.push_back(ParsedStat{statName, static_cast<float>(val), isF});
            } else if (!SkipJsonValue(json, pos)) {
                break;
            }
        }
    }
    return out;
}

ParsedSave ParseIniAchievements(std::string_view ini) {
    ParsedSave out;
    std::unordered_map<std::string, std::size_t> seen;

    std::string currentSection;
    bool sectionAchieved = false;
    std::uint32_t sectionTime = 0;

    auto isFlatSection = [](const std::string& sec) {
        const std::string low = ToLowerAscii(sec);
        return low == "steamachievements" || low == "achievements" || low == "steam";
    };

    auto flushSection = [&]() {
        if (!currentSection.empty() && !isFlatSection(currentSection) && sectionAchieved) {
            RecordUnlock(out.unlocks, seen, currentSection, sectionTime);
        }
        sectionAchieved = false;
        sectionTime = 0;
    };

    std::size_t lineStart = 0;
    while (lineStart <= ini.size()) {
        std::size_t lineEnd = ini.find('\n', lineStart);
        if (lineEnd == std::string_view::npos)
            lineEnd = ini.size();
        const std::string_view line = Trim(ini.substr(lineStart, lineEnd - lineStart));
        lineStart = lineEnd + 1;

        if (line.empty() || line.front() == ';' || line.front() == '#')
            continue;
        if (line.front() == '[' && line.back() == ']') {
            flushSection();
            currentSection = std::string(Trim(line.substr(1, line.size() - 2)));
            continue;
        }
        const std::size_t eq = line.find('=');
        if (eq == std::string_view::npos)
            continue;
        const std::string_view key = Trim(line.substr(0, eq));
        const std::string_view val = Trim(line.substr(eq + 1));
        if (key.empty() || currentSection.empty())
            continue;

        if (isFlatSection(currentSection)) {
            const std::string lowKey = ToLowerAscii(key);
            if (lowKey == "count" || lowKey == "total" || lowKey == "version")
                continue;
            // Format: ACH_NAME=1 or ACH_NAME=1,1700000777 or ACH_NAME=true
            const std::size_t comma = val.find(',');
            const std::string_view statePart = (comma == std::string_view::npos) ? val : val.substr(0, comma);
            if (!IsTruthyIni(statePart))
                continue;
            std::uint32_t unlockTime = 0;
            if (comma != std::string_view::npos)
                ParseUint32(val.substr(comma + 1), unlockTime);
            RecordUnlock(out.unlocks, seen, std::string(key), unlockTime);
        } else {
            const std::string lowKey = ToLowerAscii(key);
            if (lowKey == "achieved" || lowKey == "unlocked" || lowKey == "earned") {
                sectionAchieved = IsTruthyIni(val);
            } else if (lowKey == "unlocktime" || lowKey == "time" || lowKey == "earnedtime") {
                ParseUint32(val, sectionTime);
            }
        }
    }
    flushSection();
    return out;
}

std::string ExportGoldbergAchievementsJson(const SchemaFileInput& schema) {
    std::string out = "[\n";
    bool first = true;
    for (const auto& entry : schema.entries) {
        if (entry.internalName.empty())
            continue;
        if (!first)
            out += ",\n";
        first = false;
        out += "  {\n";
        out += "    \"name\": \"" + ac::jsonw::Escape(entry.internalName) + "\",\n";
        out += "    \"displayName\": \"" + ac::jsonw::Escape(entry.name) + "\",\n";
        out += "    \"description\": \"" + ac::jsonw::Escape(entry.description) + "\",\n";
        out += "    \"hidden\": ";
        out += entry.hidden ? "1" : "0";
        out += ",\n";
        const std::string icon = entry.icon.empty() ? std::string() : ("achievement_images/" + entry.icon);
        const std::string iconGray = entry.iconGray.empty() ? std::string() : ("achievement_images/" + entry.iconGray);
        out += "    \"icon\": \"" + ac::jsonw::Escape(icon) + "\",\n";
        out += "    \"icongray\": \"" + ac::jsonw::Escape(iconGray) + "\"\n";
        out += "  }";
    }
    out += "\n]\n";
    return out;
}

CrackKind ClassifyCrackMarkers(const std::vector<std::string>& presentFiles, bool valveVersioned) {
    bool hasOnlineFix = false;
    bool hasGoldberg = false;
    bool hasRune = false;
    bool hasCodex = false;
    bool hasEmpress = false;
    bool hasTenoke = false;
    bool hasSse = false;

    for (const std::string& raw : presentFiles) {
        const std::string name = ToLowerAscii(raw);
        if (name == "onlinefix.ini" || name == "onlinefix64.dll" || name == "onlinefix.dll")
            hasOnlineFix = true;
        else if (name == "steam_settings" || name == "goldberg_steam_emu" || name == "coldclient.ini" ||
                 name == "steam_appid.txt.gbe")
            hasGoldberg = true;
        else if (name == "rune.ini")
            hasRune = true;
        else if (name == "codex.ini" || name == "steam_emu.ini")
            hasCodex = true;
        else if (name == "emp.dll" || name == "empress.ini")
            hasEmpress = true;
        else if (name == "tenoke.ini")
            hasTenoke = true;
        else if (name == "smartsteamemu.ini")
            hasSse = true;
    }

    if (hasOnlineFix)
        return CrackKind::OnlineFix;
    if (hasGoldberg)
        return CrackKind::Goldberg;
    if (hasRune)
        return CrackKind::Rune;
    if (hasCodex)
        return CrackKind::Codex;
    if (hasEmpress)
        return CrackKind::Empress;
    if (hasTenoke)
        return CrackKind::Tenoke;
    if (hasSse)
        return CrackKind::SmartSteamEmu;
    if (!valveVersioned)
        return CrackKind::UnknownEmu;
    return CrackKind::None;
}

} // namespace ac::achieve::emu
