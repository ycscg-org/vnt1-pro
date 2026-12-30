use std::collections::HashMap;
use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;

use crate::channel::context::ChannelContext;
use crate::cipher::Cipher;
use crate::compression::Compressor;
use crate::external_route::ExternalRoute;
use crate::handle::tun_tap::DeviceStop;
use crate::handle::{CurrentDeviceInfo, PeerDeviceInfo};
#[cfg(feature = "ip_proxy")]
use crate::ip_proxy::IpProxyMap;
use crate::tun_tap_device::vnt_device::DeviceWrite;
use crate::util::StopManager;
use crossbeam_utils::atomic::AtomicCell;
use parking_lot::Mutex;
use tun_rs::SyncDevice;

/// 等待 tun 读线程退出的上限。
///
/// 读循环靠“poll 超时 + 停止标志”退出（见 `handle/tun_tap/platform.rs`），
/// 正常在 `TUN_READ_POLL_TIMEOUT_MS`（100ms）内结束；这里只作兜底，
/// 避免读线程异常卡住时把调用方永久拖死。
const DEVICE_STOP_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(2000);

#[repr(transparent)]
#[derive(Clone, Default)]
pub struct DeviceAdapter {
    tun: Arc<Mutex<Option<Arc<SyncDevice>>>>,
}

impl DeviceAdapter {
    pub fn insert(&self, device: Arc<SyncDevice>) {
        let r = self.tun.lock().replace(device);
        assert!(r.is_none());
    }
    /// 要保证先remove 再insert
    pub fn remove(&self) {
        drop(self.tun.lock().take());
    }
}

impl DeviceWrite for DeviceAdapter {
    #[inline]
    fn write(&self, buf: &[u8]) -> io::Result<usize> {
        if let Some(tun) = self.tun.lock().as_ref() {
            tun.send(buf)
        } else {
            Err(io::Error::new(io::ErrorKind::NotFound, "not tun device"))
        }
    }

    fn into_device_adapter(self) -> DeviceAdapter {
        self
    }
}

#[derive(Clone)]
pub struct TunDeviceHelper {
    inner: Arc<Mutex<TunDeviceHelperInner>>,
    device_adapter: DeviceAdapter,
    device_stop: Arc<Mutex<Option<DeviceStop>>>,
}

#[derive(Clone)]
struct TunDeviceHelperInner {
    stop_manager: StopManager,
    context: ChannelContext,
    current_device: Arc<AtomicCell<CurrentDeviceInfo>>,
    ip_route: ExternalRoute,
    #[cfg(feature = "ip_proxy")]
    ip_proxy_map: Option<IpProxyMap>,
    client_cipher: Cipher,
    server_cipher: Cipher,
    device_map: Arc<Mutex<(u16, HashMap<Ipv4Addr, PeerDeviceInfo>)>>,
    compressor: Compressor,
}

impl TunDeviceHelper {
    pub fn new(
        stop_manager: StopManager,
        context: ChannelContext,
        current_device: Arc<AtomicCell<CurrentDeviceInfo>>,
        ip_route: ExternalRoute,
        #[cfg(feature = "ip_proxy")] ip_proxy_map: Option<IpProxyMap>,
        client_cipher: Cipher,
        server_cipher: Cipher,
        device_map: Arc<Mutex<(u16, HashMap<Ipv4Addr, PeerDeviceInfo>)>>,
        compressor: Compressor,
        device_adapter: DeviceAdapter,
    ) -> Self {
        let inner = TunDeviceHelperInner {
            stop_manager,
            context,
            current_device,
            ip_route,
            #[cfg(feature = "ip_proxy")]
            ip_proxy_map,
            client_cipher,
            server_cipher,
            device_map,
            compressor,
        };
        Self {
            inner: Arc::new(Mutex::new(inner)),
            device_adapter,
            device_stop: Default::default(),
        }
    }
    pub fn stop(&self) {
        //先停止旧的，再启动新的，改变旧网卡的IP太麻烦
        if let Some(device_stop) = self.device_stop.lock().take() {
            self.device_adapter.remove();
            // 通知读循环退出：停止标志在 handle/tun_tap/platform.rs 里设置，
            // 那里靠 poll 超时（100ms）周期醒来检查标志，所以这里不是死等。
            device_stop.stop();
            // 必须等读线程真的退出再返回：否则旧 fd 还占着，安卓侧重新 establish()
            // 拿到的 fd 很可能复用同一个号码，旧读线程就变在读新网卡，甚至在新设备
            // 建立后把新 fd 关掉。
            // 但等待必须有上限：读线程一旦异常卡住，绝不能把调用方（安卓的虚拟IP变化
            // 重建发生在主收包线程里）永久拖死——那会导致整条隧道连虚拟IP都不通。
            let start = std::time::Instant::now();
            while !device_stop.is_stopped() {
                if start.elapsed() >= DEVICE_STOP_WAIT_TIMEOUT {
                    log::warn!(
                        "等待 tun 读线程退出超时（{:?}），不再等待，继续后续流程",
                        DEVICE_STOP_WAIT_TIMEOUT
                    );
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
    /// 要保证先stop 再start
    pub fn start(&self, device: Arc<SyncDevice>, allow_wire_guard: bool) -> io::Result<()> {
        self.device_adapter.insert(device.clone());
        let device_stop = DeviceStop::default();
        let s = self.device_stop.lock().replace(device_stop.clone());
        assert!(s.is_none());
        let inner = self.inner.lock().clone();
        crate::handle::tun_tap::tun_handler::start(
            inner.stop_manager,
            inner.context,
            device,
            inner.current_device,
            inner.ip_route,
            #[cfg(feature = "ip_proxy")]
            inner.ip_proxy_map,
            inner.client_cipher,
            inner.server_cipher,
            inner.device_map,
            inner.compressor,
            device_stop,
            allow_wire_guard,
        )
    }
}
