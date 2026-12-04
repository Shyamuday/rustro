@echo off
setlocal
cd /d "%~dp0" || exit /b 1
echo Starting Rustro with Kotak Neo direct TOTP login.
cargo run --locked --release --bin rustro
exit /b %errorlevel%
