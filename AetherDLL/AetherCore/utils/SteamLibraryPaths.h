#pragma once

#include <algorithm>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <string>
#include <vector>

#include "utils/Strings.h"
#include "utils/VdfText.h"
#include "utils/WinFile.h"

// ---------------------------------------------------------------------------
// Steam library discovery.
//
// One place for "every steamapps directory on this machine": the primary
// install plus each library listed in steamapps/libraryfolders.vdf. Callers
// are filesystem jobs (DirWatch, ACF maintenance), so the helper returns
// UTF-8 paths and never throws.
//
// Header-only and dependency-light: no logging, no g_state.
// ---------------------------------------------------------------------------
namespace ac::steamlibrary {

inline std::vector<std::string> SteamAppsDirs(const std::string& steamInstallPath) {
    std::vector<std::string> dirs;
    if (steamInstallPath.empty())
        return dirs;

    const std::filesystem::path primary = winfile::ToPath(steamInstallPath) / "steamapps";
    dirs.push_back(ac::strings::Narrow(primary.wstring()));

    std::ifstream input(primary / "libraryfolders.vdf");
    if (!input.is_open())
        return dirs;

    const std::string content((std::istreambuf_iterator<char>(input)), std::istreambuf_iterator<char>());
    for (const std::string& library : vdf::ExtractQuotedValues(content, "path")) {
        const std::filesystem::path steamapps = winfile::ToPath(library) / "steamapps";
        const std::string narrow = ac::strings::Narrow(steamapps.wstring());
        if (!narrow.empty() && std::find(dirs.begin(), dirs.end(), narrow) == dirs.end())
            dirs.push_back(narrow);
    }
    return dirs;
}

inline std::string NormalizeLibraryPath(const std::string& path) {
    std::string out;
    out.reserve(path.size());
    for (unsigned char c : path) {
        if (c == '/')
            out.push_back('\\');
        else if (c >= 'A' && c <= 'Z')
            out.push_back(static_cast<char>(c - 'A' + 'a'));
        else
            out.push_back(static_cast<char>(c));
    }
    while (!out.empty() && out.back() == '\\')
        out.pop_back();
    return out;
}

// True when `imagePath` resides strictly beneath one of `steamAppsDirs`
// (case-insensitive, slash-normalized, path-boundary checked).
inline bool IsPathUnderSteamLibrary(const std::string& imagePath, const std::vector<std::string>& steamAppsDirs) {
    if (imagePath.empty() || steamAppsDirs.empty())
        return false;
    const std::string imageNorm = NormalizeLibraryPath(imagePath);
    if (imageNorm.empty())
        return false;
    for (const std::string& dir : steamAppsDirs) {
        const std::string dirNorm = NormalizeLibraryPath(dir);
        if (dirNorm.empty())
            continue;
        if (imageNorm.size() > dirNorm.size() && imageNorm.compare(0, dirNorm.size(), dirNorm) == 0 &&
            imageNorm[dirNorm.size()] == '\\') {
            return true;
        }
    }
    return false;
}

} // namespace ac::steamlibrary
