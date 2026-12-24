#!/bin/sh
#
# make-vnt-ipk.sh —— 把编译好的 vnt-cli 打成 OpenWrt 可安装的 ipk 包
#
# OpenWrt 的 .ipk 不是 Debian 的 ar 归档，而是一个 gzip 过的 tar，内含三个成员：
#   ./debian-binary    固定内容 2.0
#   ./control.tar.gz   控制信息（control、postinst、prerm）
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
  ./make-vnt-ipk.sh vnt-cli-aarch64 aarch64_cortex-a53 -r 1     # 版本自动取用
  ./make-vnt-ipk.sh -l                                    # 查看常用架构名

选项：
  -a, --arch <名>      架构名（省略则按 ELF 头自动识别）
  -n, --name <名>      包名，默认 vnt-cli
  -v, --version <版>   版本；省略时自动取用程序内嵌版本（读不到则用 1.2.19）
  -r, --release <n>    release，默认 1
  -d, --depends <串>   依赖，逗号分隔（默认 libc）；传 none 表示省略整条字段
  -p, --path <路径>    安装到设备的路径，默认 /usr/bin/vnt-cli
  -o, --out <目录>     输出目录，默认 <脚本目录>/ipk
  -c, --check          打包后解包自检
      --no-postinst    不生成安装后钩子（默认生成：装完/升级后自动重启 vnt1，
                       让新程序立即生效并重新注册，无需再手工点“重启”）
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
VER=""
DEFAULT_VER=1.2.19
VER_GIVEN=0
REL=1
DEPS_OVERRIDE=""
DEST=/usr/bin/vnt-cli
OUTDIR=""
CHECK=0
VERCHECK=1
POSTINST=1

while [ $# -gt 0 ]; do
	case "$1" in
		-a|--arch)    [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; ARCH=$2; shift 2 ;;
		-n|--name)    [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; PKG=$2; shift 2 ;;
		-v|--version) [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; VER=$2; VER_GIVEN=1; shift 2 ;;
		-r|--release) [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; REL=$2; shift 2 ;;
		-d|--depends) [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; DEPS_OVERRIDE=$2; shift 2 ;;
		-p|--path)    [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; DEST=$2; shift 2 ;;
		-o|--out)     [ $# -ge 2 ] || { echo "$1 缺少参数" >&2; exit 1; }; OUTDIR=$2; shift 2 ;;
		-c|--check)   CHECK=1; shift ;;
		--no-verify-version) VERCHECK=0; shift ;;
		--no-postinst) POSTINST=0; shift ;;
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

# 依赖：显式传入优先（-d none 表示整条字段省略）；其余一律写 libc。
# OpenWrt 的 libc 是虚拟包，任何固件都必然满足，写它不引入安装风险；
# 而“空的 Depends 字段”会命中 opkg 未初始化的依赖链表并段错误退出
# （沙箱用真实 opkg 实测 100% 复现，退出码 139），“完全没有 Depends 字段”
# 在部分老版 opkg 上也会走同一条脆弱路径，故统一给一个 libc 兜底。
if [ -n "$DEPS_OVERRIDE" ]; then
	case "$DEPS_OVERRIDE" in
		none|NONE)
			DEPS=""
			echo "警告：-d none 会生成不含 Depends 字段的包。部分固件自带的 opkg 在" >&2
			echo "      读到没有依赖字段的 control 时会直接段错误（安装失败、代码 139），" >&2
			echo "      设备上装不上；如无特殊需要，建议去掉 -d none，让它带回默认的 libc 依赖。" >&2
			;;
		*)         DEPS="$DEPS_OVERRIDE" ;;
	esac
else
	DEPS="libc"
fi

# ---------------------------------------------------------------------------
# 程序版本一致性校验
#   control 里的版本号默认由 -v 给出；未给 -v 时自动取用程序内嵌版本（取不到则回退
#   DEFAULT_VER）。程序自己报的版本来自它编译所用
#   的源码（vnt/Cargo.toml 的 version）。两者独立，不一致就会出现“包名写着
#   1.2.18、设备上跑的程序仍是 1.2.16”这种错配。
#   取版本的顺序（前一条可靠，后一条只是兜底）：
#     1) 直接从二进制里读出编进去的版本串 —— VNT_VERSION 是个明文字符串常量，
#        模式匹配就能读出来，不需要能执行这个程序；交叉编译的 mipsel / aarch64
#        产物同样适用（打包机跑不了目标架构的程序，这条是唯一可靠的来源）。
#     2) 程序与打包机同架构时，执行 -h 读 “version:x.y.z”。
#     3) 向上找源码树的 vnt/Cargo.toml 读 version —— 只是兜底：源码树可能已经
#        是新版本，而 target 里还是没重新编译的旧产物，那正是第 1 条要拦的情况。
#   与 -v 不一致就中止打包；确实需要打出与程序不一致的包时用 --no-verify-version。
# ---------------------------------------------------------------------------
ver_from_embed() {
	# VNT_VERSION 在二进制里是明文字符串。只认“唯一一个”候选；
	# 出现多个（例如二进制里还嵌了别的 1.2.1x 串）就放弃，交给后面的办法判断。
	_c=$(grep -aoE '1\.2\.[1-9][0-9]+' "$1" 2>/dev/null | sort -u)
	_n=$(printf '%s\n' "$_c" | grep -c '[0-9]' || true)
	[ "$_n" = "1" ] || return 1
	printf '%s\n' "$_c"
}

ver_from_bin() {
	"$1" -h 2>/dev/null | sed -n 's/^[vV]ersion[:：][[:space:]]*//p' | head -n1 | tr -d ' \r'
}

ver_from_src() {
	_dir="$1"
	_i=0
	while [ -n "$_dir" ] && [ "$_dir" != "/" ] && [ "$_i" -lt 8 ]; do
		if [ -f "$_dir/vnt/Cargo.toml" ]; then
			sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$_dir/vnt/Cargo.toml" 2>/dev/null | head -n1
			return 0
		fi
		_dir=$(dirname "$_dir")
		_i=$((_i + 1))
	done
	return 1
}

BINVER=""
VERFROM=""
if [ "$VERCHECK" = "1" ] || [ -z "$VER" ]; then
	BINVER=$(ver_from_embed "$BIN" 2>/dev/null || true)
	VERFROM=""
	if [ -n "$BINVER" ]; then
		VERFROM="二进制内嵌版本串（跨架构也能读，最可靠）"
	else
		BINVER=$(ver_from_bin "$BIN" 2>/dev/null || true)
		if [ -n "$BINVER" ]; then
			VERFROM="程序自身 -h 输出"
		else
			BINVER=$(ver_from_src "$(dirname "$BIN")" 2>/dev/null || true)
			if [ -n "$BINVER" ]; then
				VERFROM="源码 vnt/Cargo.toml（兜底：没能读出二进制内嵌版本，注意 target 里的产物可能不是这份源码编出来的）"
			fi
		fi
	fi
	if [ -n "$BINVER" ]; then
		if [ -z "$VER" ]; then
			VER=$BINVER
			echo "未指定 -v，已自动取用程序内嵌版本：$VER（取自${VERFROM}）"
		elif [ "$BINVER" != "$VER" ]; then
			echo "错误：包版本(-v) 是 $VER，而程序实际版本是 $BINVER（取自${VERFROM}）。" >&2
			echo "      这样打出的包“名为 $VER、实为 $BINVER”：设备上包的版本看着是 $VER，" >&2
			echo "      运行时自报的版本却仍是 $BINVER（插件页面会显示“当前版本”与“安装包版本”不一致）。" >&2
			echo "      最常见的原因是 target 目录里还是旧产物——更新源码（尤其用 mv 覆盖时遇到同名" >&2
			echo "      非空目录只报 Directory not empty、vnt/Cargo.toml 根本没被替换）后没有重新编译，" >&2
			echo "      或者编译命令只编了另一个架构。请先重新编译本架构，再核对：" >&2
			echo "        grep -aoE '1\\.2\\.[1-9][0-9]+' \"$BIN\" | sort -u     # 这里应只输出 $VER" >&2
			echo "      确认无误后可以用 -v $BINVER 出包，或用 --no-verify-version 跳过校验。" >&2
			exit 1
		else
			echo "版本校验通过：程序实际版本 $BINVER（取自${VERFROM}），与包版本一致"
		fi
	else
		if [ -z "$VER" ]; then
			VER=$DEFAULT_VER
			echo "警告：没能从程序读出内嵌版本（二进制内嵌串、-h 输出、源码树都没读到），" >&2
			echo "      已回退到默认版本 $VER；建议用 -v 显式指定，以免包名与程序实际版本不符。" >&2
		else
			echo "提示：既没能从二进制里读出内嵌版本，也无法执行它，向上也没找到源码树的" >&2
			echo "      vnt/Cargo.toml，已跳过版本校验；打包前请自行确认 -v $VER 与程序实际版本一致。" >&2
		fi
	fi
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
	printf 'Maintainer: ycscg\n'
	printf 'Architecture: %s\n' "$ARCH"
	printf 'Installed-Size: %s\n' "$ISIZE"
	printf 'Description: VNT client CLI (vnt %s, subnet report enabled)\n' "$VER"
	printf ' VNT 异地组网客户端命令行程序；本包由自行编译的 vnt-cli 打成，\n'
	printf ' 支持向服务端上报本机局域网网段并接收其它客户端网段路由。\n'
} > "$CTRL/control"

# ---------------------------------------------------------------------------
# 安装后钩子：postinst / prerm
#
#   opkg/apk 安装只会替换 /usr/bin/vnt-cli 这个文件，**不会**重启插件服务，
#   于是设备上继续跑着升级前的旧进程：包名是新的、实际运行的程序还是旧的，
#   表现为“装完没反应，必须手工点插件页面的‘重启’才重新注册组网”。
#   这里在安装/升级后自动重启一次 vnt1 服务，让新程序立即生效。
#   卸载时（prerm remove）先停服务并结束残留进程，避免留下无人管理的 vnt-cli。
#   $IPKG_INSTROOT 非空表示离线解包构建（Image 构建），此时不执行任何动作。
# ---------------------------------------------------------------------------
if [ "$POSTINST" = "1" ]; then
	cat > "$CTRL/postinst" <<'EOF'
#!/bin/sh
[ -n "$IPKG_INSTROOT" ] && exit 0
[ -x /etc/init.d/vnt1 ] || exit 0
# 只在客户端处于启用状态时重启，避免把没启用的服务拉起来
[ "$(uci -q get vnt1.@vnt-cli[0].enabled)" = "1" ] || exit 0
/etc/init.d/vnt1 restart >/dev/null 2>&1
exit 0
EOF
	cat > "$CTRL/prerm" <<'EOF'
#!/bin/sh
[ -n "$IPKG_INSTROOT" ] && exit 0
# 仅卸载时处理：升级过程中的抖动交给 postinst 的重启兜住
case "$1" in
remove|purge)
	[ -x /etc/init.d/vnt1 ] && /etc/init.d/vnt1 stop >/dev/null 2>&1
	pids="$(pidof vnt-cli 2>/dev/null)"
	if [ -n "$pids" ]; then
		kill $pids 2>/dev/null
		sleep 1
		pids="$(pidof vnt-cli 2>/dev/null)"
		[ -n "$pids" ] && kill -9 $pids 2>/dev/null
	fi
	;;
esac
exit 0
EOF
	chmod 755 "$CTRL/postinst" "$CTRL/prerm"
fi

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
	echo "-- control 成员 --"
	(cd "$CHK" && tar tzf control.tar.gz)
	echo "-- postinst --"
	(cd "$CHK" && [ -f c/postinst ] && cat c/postinst || echo "（无）")
	echo "-- prerm --"
	(cd "$CHK" && [ -f c/prerm ] && cat c/prerm || echo "（无）")
	echo "-- data 文件与权限 --"
	(cd "$CHK" && mkdir -p d && tar xzf data.tar.gz -C d && find d -mindepth 1 -printf '%M %p\n')
fi
