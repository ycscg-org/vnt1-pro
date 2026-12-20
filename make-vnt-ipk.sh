#!/bin/sh
#
# make-vnt-ipk.sh —— 把编译好的 vnt-cli 打成 OpenWrt 可安装的 ipk 包
#
# OpenWrt 的 .ipk 不是 Debian 的 ar 归档，而是一个 gzip 过的 tar，内含三个成员：
#   ./debian-binary    固定内容 2.0
#   ./control.tar.gz   控制信息（本脚本只放 ./control）
#   ./data.tar.gz      实际安装的文件（本脚本放 ./usr/bin/vnt-cli）
# 因此本脚本不依赖 OpenWrt SDK，在普通 Linux 上就能生成，
# 产物放进 ImageBuilder 的 packages/ 目录即可参与固件打包。
#
set -eu
LC_ALL=C
export LC_ALL

SELF_DIR="$(cd "$(dirname "$0")" && pwd)"

# 固定时间戳（2026-01-01 00:00:00 UTC）；配合 gzip -n 与 --sort=name，
# 同一份输入每次打出来的 ipk 逐字节一致，便于核对包内容有没有变。
EPOCH=1767225600
TAROPT="--format=gnu --numeric-owner --owner=0 --group=0 --sort=name --mtime=@$EPOCH"

usage() {
	cat <<'EOF'
make-vnt-ipk.sh —— 把编译好的 vnt-cli 打成 OpenWrt 可安装的 ipk 包

用法：
  ./make-vnt-ipk.sh <vnt-cli 二进制> [架构名] [选项]

常用示例：
  ./make-vnt-ipk.sh vnt-cli-mipsel                        # 自动识别架构
  ./make-vnt-ipk.sh vnt-cli-mipsel mipsel_24kc            # 显式指定架构
  ./make-vnt-ipk.sh vnt-cli-aarch64 aarch64_cortex-a53 -v 1.2.18 -r 1
  ./make-vnt-ipk.sh -l                                    # 查看常用架构名

选项：
  -a, --arch <名>      架构名（省略则按 ELF 头自动识别）
  -n, --name <名>      包名，默认 vnt-cli
  -v, --version <版>   版本，默认 1.2.18
  -r, --release <n>    release，默认 1
  -d, --depends <串>   依赖，逗号分隔；省略则自动判定（静态链接为空）
  -p, --path <路径>    安装到设备的路径，默认 /usr/bin/vnt-cli
  -o, --out <目录>     输出目录，默认 <脚本目录>/ipk
  -c, --check          打包后解包自检
  -l, --list-arch      列出常用架构名
  -h, --help           显示本帮助

产物：
  <包名>_<版本>-<release>_<架构>.ipk
EOF
}

list_arch() {
	cat <<'EOF'
常用 OpenWrt 包架构名（写进 control 的 Architecture 字段）：
  mipsel_24kc              ramips/mt7621 等 MIPS 小端机型（新路由 3、D-Team Newifi D2）
  mipsel_24kc_24kf         ramips 硬浮点变体（少见）
  aarch64_cortex-a53       qualcommax/ipq60xx（京东云亚瑟 AX1800 Pro）、ipq807x、mt7622
  aarch64_cortex-a55       部分较新平台
  arm_cortex-a7_neon-vfpv4 ipq40xx 等 32 位 ARM
  x86_64                   x86 软路由 / 虚拟机
  all                      与架构无关的纯脚本包
EOF
}

# 从 ELF 头识别架构；失败返回非零
detect_arch() {
	f=$1
	machine=""
	dataenc=""
	if command -v readelf >/dev/null 2>&1; then
		hdr=$(readelf -h "$f" 2>/dev/null || true)
		machine=$(printf '%s\n' "$hdr" | sed -n 's/^  Machine: *//p' | head -n1)
		dataenc=$(printf '%s\n' "$hdr" | sed -n 's/^  Data: *//p' | head -n1)
	fi
	case "$machine" in
		*MIPS*)
			case "$dataenc" in
				*little*) printf 'mipsel_24kc\n' ;;
				*)        printf 'mips_24kc\n' ;;
			esac ;;
		*AArch64*|*aarch64*)
			printf 'aarch64_cortex-a53\n' ;;
		*X86-64*|*x86-64*)
			printf 'x86_64\n' ;;
		*)
			return 1 ;;
	esac
}

BIN=""
ARCH=""
PKG=vnt-cli
VER=1.2.18
REL=1
DEPS_OVERRIDE=""
DEST=/usr/bin/vnt-cli
OUTDIR=""
CHECK=0

while [ $# -gt 0 ]; do
	case "$1" in
		-a|--arch)    [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; ARCH=$2; shift 2 ;;
		-n|--name)    [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; PKG=$2; shift 2 ;;
		-v|--version) [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; VER=$2; shift 2 ;;
		-r|--release) [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; REL=$2; shift 2 ;;
		-d|--depends) [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; DEPS_OVERRIDE=$2; shift 2 ;;
		-p|--path)    [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; DEST=$2; shift 2 ;;
		-o|--out)     [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; OUTDIR=$2; shift 2 ;;
		-c|--check)   CHECK=1; shift ;;
		-l|--list-arch) list_arch; exit 0 ;;
		-h|--help)    usage; exit 0 ;;
		-*)           echo "未知选项：$1" >&2; usage >&2; exit 1 ;;
		*)
			if [ -z "$BIN" ]; then BIN=$1
			elif [ -z "$ARCH" ]; then ARCH=$1
			else echo "多余的参数：$1" >&2; exit 1
			fi
			shift ;;
	esac
done

[ -n "$BIN" ] || { echo "请给出 vnt-cli 二进制路径（用法见 -h）" >&2; exit 1; }
[ -f "$BIN" ] || { echo "找不到文件：$BIN" >&2; exit 1; }
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"

# 目标路径必须落在 /usr/bin 之类的绝对路径下
case "$DEST" in
	/*) ;;
	*) echo "安装路径必须是绝对路径：$DEST" >&2; exit 1 ;;
esac
case "$DEST" in
	*/../*|*/..|*//*|*/./*) echo "安装路径不能含 ../ 或 // ：$DEST" >&2; exit 1 ;;
esac

ELFINFO=""
if command -v file >/dev/null 2>&1; then ELFINFO=$(file -b "$BIN" 2>/dev/null || true); fi
case "$ELFINFO" in
	*ELF*) ;;
	"")    ;;
	*) echo "警告：$BIN 看起来不是 ELF 可执行文件（$ELFINFO），仍继续打包" >&2 ;;
esac

if [ -z "$ARCH" ]; then
	ARCH=$(detect_arch "$BIN" 2>/dev/null || true)
	[ -n "$ARCH" ] || { echo "无法自动识别架构，请显式指定：-a <架构名>（可用 -l 查看常用值）" >&2; exit 1; }
	echo "自动识别架构：$ARCH"
fi
case "$ARCH" in
	*[!A-Za-z0-9_-]*) echo "架构名含非法字符：$ARCH" >&2; exit 1 ;;
esac

# 依赖：显式传入优先；否则有动态依赖时写 libc，纯静态链接留空
if [ -n "$DEPS_OVERRIDE" ]; then
	DEPS="$DEPS_OVERRIDE"
elif command -v readelf >/dev/null 2>&1; then
	if readelf -d "$BIN" 2>/dev/null | grep -q '(NEEDED)'; then DEPS="libc"; else DEPS=""; fi
else
	DEPS="libc"
fi

OUTDIR=${OUTDIR:-$SELF_DIR/ipk}
mkdir -p "$OUTDIR"
OUTDIR="$(cd "$OUTDIR" && pwd)"
OUT="$OUTDIR/${PKG}_${VER}-${REL}_${ARCH}.ipk"

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT INT TERM

# ---------------------------------------------------------------------------
# data：实际安装的文件树
# ---------------------------------------------------------------------------
DATA="$WORK/data"
RELDIR="${DEST#/}"
RELDIR="${RELDIR%/*}"
mkdir -p "$DATA/$RELDIR"
chmod 755 "$DATA"
# 逐级把目录权限设为 755（默认 umask 会建出 700，装到设备上会进不去）
_d="$DATA"
_IFS_OLD=$IFS; IFS='/'
for _p in $(printf '%s' "$RELDIR"); do
	_d="$_d/$_p"
	chmod 755 "$_d"
done
IFS=$_IFS_OLD
install -m 755 "$BIN" "$DATA/$RELDIR/$(basename "$DEST")"

( cd "$DATA" && tar $TAROPT -cf - . ) | gzip -n > "$WORK/data.tar.gz"

# ---------------------------------------------------------------------------
# control
# ---------------------------------------------------------------------------
CTRL="$WORK/ctrl"
mkdir -p "$CTRL"
ISIZE=$(find "$DATA" -type f -printf '%s\n' | awk '{s+=$1} END{printf "%d", s+0}')
[ -n "$ISIZE" ] || ISIZE=0

{
	printf 'Package: %s\n' "$PKG"
	printf 'Version: %s-%s\n' "$VER" "$REL"
	# 依赖为空时必须整个字段省略，不能写成 "Depends: " 空行：
	# opkg 解析空依赖字段会空指针解引用并段错误退出（退出码 139），
	# 表现为在路由器/Web 界面安装时直接崩、装不上。
	[ -z "$DEPS" ] || printf 'Depends: %s\n' "$DEPS"
	printf 'Source: vnt\n'
	printf 'SourceName: vnt\n'
	printf 'Section: net\n'
	printf 'Priority: optional\n'
	printf 'Maintainer: ycscg\n'
	printf 'Architecture: %s\n' "$ARCH"
	printf 'Installed-Size: %s\n' "$ISIZE"
	printf 'Description: VNT client CLI (vnt %s, subnet report enabled)\n' "$VER"
	printf ' VNT 异地组网客户端命令行程序；本包由自行编译的 vnt-cli 打成，\n'
	printf ' 支持向服务端上报本机局域网网段并接收其它客户端网段路由。\n'
} > "$CTRL/control"

( cd "$CTRL" && tar $TAROPT -cf - . ) | gzip -n > "$WORK/control.tar.gz"

# ---------------------------------------------------------------------------
# 外层 ipk：gzip 过的 tar，成员 ./debian-binary ./control.tar.gz ./data.tar.gz
# ---------------------------------------------------------------------------
printf '2.0\n' > "$WORK/debian-binary"
chmod 644 "$WORK/debian-binary"
# 成员顺序对齐 OpenWrt 官方 ipk：debian-binary → data.tar.gz → control.tar.gz
( cd "$WORK" && tar $TAROPT -cf - ./debian-binary ./data.tar.gz ./control.tar.gz ) \
	| gzip -n - > "$OUT"

echo
echo "已生成：$OUT"
echo "  包名      : $PKG"
echo "  版本      : $VER-$REL"
echo "  架构      : $ARCH"
echo "  安装路径  : $DEST"
echo "  依赖      : ${DEPS:-（无）}"
echo "  大小      : $(du -h "$OUT" | cut -f1)"
echo "  SHA-256   : $(sha256sum "$OUT" | cut -d' ' -f1)"

if [ "$CHECK" = "1" ]; then
	echo
	echo "== 解包自检 =="
	CHK="$WORK/chk"
	mkdir -p "$CHK"
	tar xzf "$OUT" -C "$CHK"
	echo "-- 外层成员 --"
	tar tzf "$OUT"
	echo "-- debian-binary --"
	cat "$CHK/debian-binary"
	echo "-- control --"
	(cd "$CHK" && mkdir -p c && tar xzf control.tar.gz -C c && cat c/control)
	echo "-- data 文件与权限 --"
	(cd "$CHK" && mkdir -p d && tar xzf data.tar.gz -C d && find d -mindepth 1 -printf '%M %p\n')
fi
