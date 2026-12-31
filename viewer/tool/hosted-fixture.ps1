#requires -Version 7.0

# Only hook-enabled fixtures own a database connection. Their stdout announces
# readiness. Closing stdin lets Rust drop the schema before we delete the client.
function Open-HostedTestFixture {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$Executable,
        [Parameter(Mandatory)][string[]]$Arguments,
        [Parameter(Mandatory)][string]$WorkingDirectory,
        [ValidateRange(1, 3600)][int]$TimeoutSeconds = 120
    )

    if ([string]::IsNullOrWhiteSpace($env:TASKS_TEST_PG_CONFIG) -or
        -not (Test-Path -LiteralPath $env:TASKS_TEST_PG_CONFIG -PathType Leaf)) {
        throw 'Set TASKS_TEST_PG_CONFIG to the connection file of a dedicated PostgreSQL 19 test database.'
    }
    $start = [System.Diagnostics.ProcessStartInfo]::new()
    $start.FileName = (Resolve-Path -LiteralPath $Executable -ErrorAction Stop).Path
    $start.WorkingDirectory = (Resolve-Path -LiteralPath $WorkingDirectory -ErrorAction Stop).Path
    $start.Environment['TASKS_TEST_PG_CONFIG'] = (Resolve-Path -LiteralPath $env:TASKS_TEST_PG_CONFIG).Path
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $start.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    foreach ($argument in $Arguments) {
        $start.ArgumentList.Add($argument)
    }
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    $process = [System.Diagnostics.Process]::Start($start)
    try {
        $errors = $process.StandardError.ReadToEndAsync()
        $ready = $process.StandardOutput.ReadLineAsync()
        if (-not $ready.Wait($TimeoutSeconds * 1000)) {
            throw "Timed out waiting for $Executable to create its test schema."
        }
        $line = $ready.GetAwaiter().GetResult()
        if ([string]::IsNullOrWhiteSpace($line)) {
            if ($process.WaitForExit(5000)) {
                throw "Hosted fixture exited before readiness. $($errors.GetAwaiter().GetResult())"
            }
            throw 'Hosted fixture did not announce readiness.'
        }
        $payload = $line | ConvertFrom-Json -ErrorAction Stop
        if (-not $payload.server_id) {
            throw 'Hosted fixture did not return a server identity.'
        }
        return [pscustomobject]@{
            Process = $process
            Payload = $payload
            Errors = $errors
            Milliseconds = $timer.ElapsedMilliseconds
        }
    }
    catch {
        $process.StandardInput.Close()
        if (-not $process.WaitForExit(30000)) {
            $process.Kill($true)
            $process.WaitForExit()
            Write-Warning 'Fixture startup stalled. Check the dedicated database for an abandoned test schema.'
        }
        $process.Dispose()
        throw
    }
}

function Close-HostedTestFixture {
    [CmdletBinding()]
    param([Parameter(Mandatory)][object]$Fixture)

    $process = $Fixture.Process
    if ($null -eq $process) { return }
    try {
        $process.StandardInput.Close()
        if (-not $process.WaitForExit(30000)) {
            $process.Kill($true)
            $process.WaitForExit()
            throw 'Fixture shutdown timed out. Check the dedicated database for an abandoned test schema.'
        }
        if ($process.ExitCode -ne 0) {
            throw "Hosted fixture exited with code $($process.ExitCode). $($Fixture.Errors.GetAwaiter().GetResult())"
        }
    }
    finally {
        $process.Dispose()
        $Fixture.Process = $null
    }
}
