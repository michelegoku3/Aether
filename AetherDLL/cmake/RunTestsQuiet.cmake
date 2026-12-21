# Run ctest and print only the summary on success; on failure print the
# filtered output (passed-test lines removed, failure output kept) and
# fail the build. Keeps "Build All" console/agent output free of the
# per-test Passed list while a red test still breaks the build.
#
# Expected -D variables: CTEST (ctest executable), CONFIG, BINARY_DIR.

execute_process(
    COMMAND "${CTEST}" --output-on-failure -C "${CONFIG}"
    WORKING_DIRECTORY "${BINARY_DIR}"
    OUTPUT_VARIABLE _out
    ERROR_VARIABLE _err
    RESULT_VARIABLE _rc)

string(REPLACE "\r\n" "\n" _all "${_out}\n${_err}")
string(REPLACE ";" "\\;" _lines "${_all}")
string(REPLACE "\n" ";" _lines "${_lines}")

set(_kept "")
foreach(_line IN LISTS _lines)
    if(_line MATCHES "^[ \t]*Start[ \t]+[0-9]+:")
        continue()
    endif()
    if(_line MATCHES "Test[ \t]+#[0-9]+:.*Passed")
        continue()
    endif()
    list(APPEND _kept "${_line}")
endforeach()

if(_rc EQUAL 0)
    foreach(_line IN LISTS _kept)
        if(_line MATCHES "tests passed|Total Test time")
            message(STATUS "${_line}")
        endif()
    endforeach()
else()
    string(REPLACE ";" "\n" _report "${_kept}")
    message("${_report}")
    message(FATAL_ERROR "[AetherDLL] unit tests failed (ctest exit ${_rc})")
endif()
