apk abi="arm64-v8a":
    android/build.sh --abi {{abi}}

install abi="arm64-v8a": (apk abi)
    adb install -r dist/dark-scruple-wallet-{{abi}}.apk
