#Requires -Version 7.0
# Ten independent repetitions. Fail on the first regression or missing case.
$ErrorActionPreference = 'Stop'
$prior = $env:YQDESK_PROGRAM_DATA
Push-Location -LiteralPath (Join-Path $PSScriptRoot '..')
function Invoke-YqRegression([string[]]$Target, [string[]]$Cases) {
    $output = @(cargo test --locked @Target -- --exact @Cases)
    $status = $LASTEXITCODE
    $output | Write-Output
    if ($status -ne 0) { throw "Test command failed ($status)" }
    foreach ($case in $Cases) {
        if ("test $case ... ok" -cnotin $output) { throw "Missing success for $case" }
    }
}
try {
    for ($round = 1; $round -le 10; $round++) {
        $env:YQDESK_PROGRAM_DATA = Join-Path ([IO.Path]::GetTempPath()) ("yqdesk-phase3-" + [guid]::NewGuid())
        Invoke-YqRegression -Target @('-p','yq-ffi','--lib') -Cases @(
            'gnb_dial::loopback::live_direct_path_matches_the_mesh_peer_and_both_session_identities',
            'gnb_dial::loopback::unreachable_mesh_recovers_to_a_selected_local_relay_for_the_same_peer',
            'gnb_dial::loopback::direct_authorization_rejection_never_retries_via_relay',
            'gnb_dial::loopback::changed_directory_or_probe_identity_stops_before_either_dial',
            'controller_host::route_tests::supervisor_recovers_via_relay_then_selects_the_same_peer_on_a_new_mesh_socket'
        )
        Invoke-YqRegression -Target @('-p','yq-core','--test','file_engine') -Cases @(
            'folder_offer_and_pull_pack_transfer_unpack_and_clean_temp_bundles',
            'pause_holds_and_resume_continues'
        )
        Invoke-YqRegression -Target @('--release','-p','yq-core','--test','receiver_pipeline') -Cases @(
            'a_lone_recovery_frame_does_not_hide_the_next_stall'
        )
        Write-Output "Phase 3 regression round $round/10 passed"
    }
} finally {
    $env:YQDESK_PROGRAM_DATA = $prior
    Pop-Location
}
