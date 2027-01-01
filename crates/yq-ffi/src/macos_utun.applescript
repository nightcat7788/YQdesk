on run argv
    -- Execute only the signed helper embedded in this build, from a root-owned directory.
    set sourcePath to quoted form of ((item 1 of argv) & "/helper")
    set socketPath to quoted form of ((item 1 of argv) & "/sock")
    set leaseIP to quoted form of (item 2 of argv)
    set ownerID to quoted form of (item 3 of argv)
    set digest to quoted form of (item 4 of argv)
    set setup to "set -eu
umask 077
d=$(/usr/bin/mktemp -d /private/var/run/yqdesk.XXXXXXXX)
trap '/bin/rm -f \"$d/helper\"; /bin/rmdir \"$d\"' EXIT
/bin/cp -P " & sourcePath & " \"$d/helper\"
cd \"$d\"
[ -f helper ] && [ ! -L helper ] || exit 1
[ \"$(/usr/bin/shasum -a 256 helper)\" = " & digest & "\"  helper\" ] || exit 1
/bin/chmod 700 helper
./helper " & socketPath & " " & leaseIP & " " & ownerID
    do shell script setup with administrator privileges with prompt "YQdesk 需要创建临时虚拟网卡，用于本次 GNB 跨网连接。"
end run
