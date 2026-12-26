@echo off
cd /d "%~dp0"
if not exist iauth-0.4.5.deb (
  echo Put iauth-0.4.5.deb next to this file first.
  pause
  exit /b 1
)
echo Working. This can take a few minutes. If the phone asks for root access, allow it.
adb wait-for-device
adb push s25.sh /data/local/tmp/s25.sh || goto end
adb push iauth-0.4.5.deb /data/local/tmp/s25-iauth.deb || goto end
if exist oneios-jailbreak-s25.tar.gz adb push oneios-jailbreak-s25.tar.gz /data/local/tmp/s25-jailbreak.tar.gz || goto end
adb shell "su -c 'sh /data/local/tmp/s25.sh iauth-on /data/local/tmp/s25-iauth.deb /data/local/tmp/s25-jailbreak.tar.gz'" > iauth-on-result.txt 2>&1
type iauth-on-result.txt
adb shell rm -f /data/local/tmp/s25.sh /data/local/tmp/s25-iauth.deb /data/local/tmp/s25-jailbreak.tar.gz
:end
pause
