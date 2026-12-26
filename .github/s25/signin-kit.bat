@echo off
cd /d "%~dp0"
echo Working. This can take a few minutes. If the phone asks for root access, allow it.
adb wait-for-device
adb push s25.sh /data/local/tmp/s25.sh || goto end
adb shell "su -c 'sh /data/local/tmp/s25.sh signin-kit'" > signin-kit-result.txt 2>&1
type signin-kit-result.txt
adb shell rm -f /data/local/tmp/s25.sh
:end
pause
