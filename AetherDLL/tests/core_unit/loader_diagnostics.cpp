#include "LoaderDiagnostics.h"
#include "cases.h"

#include <fstream>
#include <string>

void LoaderDiagnosticsTest() {
    // 1. Error hints classify the actionable Win32 load failures.
    CHECK(std::string(aether::proxy::ErrorHint(ERROR_MOD_NOT_FOUND)).find("missing_dependency") != std::string::npos);
    CHECK(std::string(aether::proxy::ErrorHint(ERROR_ACCESS_DENIED)).find("access_denied") != std::string::npos);
    CHECK(std::string(aether::proxy::ErrorHint(ERROR_BAD_EXE_FORMAT)).find("bad_exe_format") != std::string::npos);
    CHECK(std::string(aether::proxy::ErrorHint(ERROR_VIRUS_INFECTED)).find("antivirus") != std::string::npos);
    CHECK(std::string(aether::proxy::ErrorHint(4551)).find("smart_app_control") != std::string::npos);
    CHECK(std::string(aether::proxy::ErrorHint(999999)).find("unknown") != std::string::npos);

    // 2. Formatting produces structured UTF-8 output with timestamp, error code, hint, and paths.
    SYSTEMTIME st{};
    st.wYear = 2026;
    st.wMonth = 12;
    st.wDay = 28;
    st.wHour = 17;
    st.wMinute = 5;
    st.wSecond = 9;
    st.wMilliseconds = 42;

    char buf[1024] = {};
    CHECK(aether::proxy::FormatLoaderError(buf, sizeof(buf), st, 1234, 5678, ERROR_MOD_NOT_FOUND,
                                           L"E:\\Steam\\steam.exe", L"E:\\Steam\\AetherCore.dll"));
    const std::string formatted(buf);
    CHECK(formatted.find("[2026-12-28 17:05:09.042]") != std::string::npos);
    CHECK(formatted.find("[PID:1234] [TID:5678]") != std::string::npos);
    CHECK(formatted.find("win32_error=126") != std::string::npos);
    CHECK(formatted.find("exe=E:\\Steam\\steam.exe") != std::string::npos);
    CHECK(formatted.find("core=E:\\Steam\\AetherCore.dll") != std::string::npos);

    // 3. Atomic write creates aethercore/loader_error.log and leaves no leftover .tmp files.
    Fixture tmp;
    const std::wstring steamDir = tmp.dir.wstring();
    CHECK(aether::proxy::WriteLoaderErrorAtomic(steamDir.c_str(), st, 1234, 5678, 4551, L"E:\\Steam\\steam.exe",
                                                L"E:\\Steam\\AetherCore.dll"));

    const fs::path logPath = tmp.dir / "aethercore" / "loader_error.log";
    CHECK(fs::is_regular_file(logPath));
    {
        std::ifstream f(logPath, std::ios::binary);
        const std::string content((std::istreambuf_iterator<char>(f)), std::istreambuf_iterator<char>());
        CHECK(content.find("win32_error=4551") != std::string::npos);
        CHECK(content.find("smart_app_control") != std::string::npos);
    }
    for (const auto& entry : fs::directory_iterator(tmp.dir / "aethercore")) {
        CHECK(entry.path().extension() != ".tmp");
    }

    // 4. Subsequent overwrite replaces atomically with the new error.
    CHECK(aether::proxy::WriteLoaderErrorAtomic(steamDir.c_str(), st, 2222, 3333, ERROR_ACCESS_DENIED,
                                                L"E:\\Steam\\steam.exe", L"E:\\Steam\\AetherCore.dll"));
    {
        std::ifstream f(logPath, std::ios::binary);
        const std::string content((std::istreambuf_iterator<char>(f)), std::istreambuf_iterator<char>());
        CHECK(content.find("win32_error=5") != std::string::npos);
        CHECK(content.find("win32_error=4551") == std::string::npos);
    }

    // 5. Clear removes the file on successful load and is idempotent when already absent.
    CHECK(aether::proxy::ClearLoaderError(steamDir.c_str()));
    CHECK(!fs::exists(logPath));
    CHECK(aether::proxy::ClearLoaderError(steamDir.c_str()));
}
