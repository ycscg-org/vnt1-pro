use crate::channel::context::ChannelContext;
use crate::channel::BUFFER_SIZE;
use crate::cipher::Cipher;
use crate::compression::Compressor;
use crate::external_route::ExternalRoute;
use crate::handle::tun_tap::DeviceStop;
use crate::handle::{CurrentDeviceInfo, PeerDeviceInfo};
#[cfg(feature = "ip_proxy")]
use crate::ip_proxy::IpProxyMap;
use crate::util::StopManager;
use crossbeam_utils::atomic::AtomicCell;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::Ipv4Addr;
#[cfg(unix)]
use std::os::unix::io::{AsRawFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tun_rs::SyncDevice;

/// 等待 tun 可读的超时（毫秒）。
///
/// Unix 上 `SyncDevice::shutdown()` 是空操作（恒返回 `Unsupported`），只调用它读线程
/// 不会退出；读循环必须靠“poll 超时醒来 + 检查停止标志”才能结束。
/// 这个值同时决定 `TunDeviceHelper::stop()` 的等待时长与空闲时的唤醒频率。
#[cfg(unix)]
const TUN_READ_POLL_TIMEOUT_MS: libc::c_int = 100;

/// 等待 tun 可读。
///
/// - `Ok(true)`：可读（读事件或错误事件都返回 true，由 `recv` 去取数据/报错）
/// - `Ok(false)`：超时，调用方回到循环顶部检查停止标志
/// - `Err`：poll 自身失败（fd 已失效等），调用方应结束读循环
#[cfg(unix)]
fn wait_readable(fd: RawFd) -> std::io::Result<bool> {
    loop {
        let mut pfd = libc::pollfd {
            fd: fd as libc::c_int,
            events: libc::POLLIN,
            revents: 0,
        };
        let ret = unsafe { libc::poll(&mut pfd, 1, TUN_READ_POLL_TIMEOUT_MS) };
        if ret > 0 {
            // 可读，或 POLLERR/POLLHUP/POLLNVAL：都交给 recv 处理，
            // 设备已失效时 recv 返回错误，读循环随之退出。
            return Ok(true);
        }
        if ret == 0 {
            return Ok(false);
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            // 被信号打断，重试
            continue;
        }
        return Err(err);
    }
}

pub(crate) fn start_simple(
    stop_manager: StopManager,
    context: &ChannelContext,
    device: Arc<SyncDevice>,
    current_device: Arc<AtomicCell<CurrentDeviceInfo>>,
    ip_route: ExternalRoute,
    #[cfg(feature = "ip_proxy")]
    ip_proxy_map: Option<IpProxyMap>,
    client_cipher: Cipher,
    server_cipher: Cipher,
    device_map: Arc<Mutex<(u16, HashMap<Ipv4Addr, PeerDeviceInfo>)>>,
    compressor: Compressor,
    device_stop: DeviceStop,
    allow_wire_guard: bool,
) -> anyhow::Result<()> {
    // 读循环的停止标志。`DeviceStop` 只表示“已通知停止”，真正让读线程退出的是它：
    // Unix（安卓/Linux）上没有可用的关机通道，`SyncDevice::shutdown()` 恒返回
    // `Unsupported`，必须靠这个标志 + poll 超时结束读循环。
    let stop_flag = Arc::new(AtomicBool::new(false));
    let worker = {
        let device = device.clone();
        let stop_flag = stop_flag.clone();
        stop_manager.add_listener("tun_device".into(), move || {
            stop_flag.store(true, Ordering::Release);
            if let Err(e) = device.shutdown() {
                // Unix 上必然走到这里（Unsupported），属预期，不是故障
                log::debug!("tun device shutdown: {:?}", e);
            }
        })?
    };
    let worker_cell = Arc::new(AtomicCell::new(Some(worker)));

    {
        let worker_cell = worker_cell.clone();
        device_stop.set_stop_fn(move || {
            if let Some(worker) = worker_cell.take() {
                worker.stop_self()
            }
        });
    }
    if let Err(e) = start_simple0(
        context,
        device,
        current_device,
        ip_route,
        #[cfg(feature = "ip_proxy")]
        ip_proxy_map,
        client_cipher,
        server_cipher,
        device_map,
        compressor,
        allow_wire_guard,
        stop_flag,
    ) {
        log::error!("{:?}", e);
    }
    device_stop.stopped();
    if let Some(worker) = worker_cell.take() {
        worker.stop_all();
    }
    Ok(())
}

fn start_simple0(
    context: &ChannelContext,
    device: Arc<SyncDevice>,
    current_device: Arc<AtomicCell<CurrentDeviceInfo>>,
    ip_route: ExternalRoute,
    #[cfg(feature = "ip_proxy")]
    ip_proxy_map: Option<IpProxyMap>,
    client_cipher: Cipher,
    server_cipher: Cipher,
    device_map: Arc<Mutex<(u16, HashMap<Ipv4Addr, PeerDeviceInfo>)>>,
    compressor: Compressor,
    allow_wire_guard: bool,
    stop_flag: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let mut buf = [0; BUFFER_SIZE];
    let mut extend = [0; BUFFER_SIZE];
    #[cfg(unix)]
    let raw_fd: RawFd = device.as_raw_fd();
    loop {
        if stop_flag.load(Ordering::Acquire) {
            break;
        }
        // Unix 上先 poll 等待可读（带超时），这样即使一直没有数据包，
        // 读循环也能周期性醒来检查停止标志；Windows 仍走原来的阻塞 recv，
        // 由 `SyncDevice::shutdown()` 打断。
        #[cfg(unix)]
        {
            match wait_readable(raw_fd) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        let len = match device.recv(&mut buf[12..]) {
            Ok(len) => len + 12,
            // 非阻塞 fd 无数据 / 被信号打断：回到循环顶部重新判断
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::Interrupted =>
            {
                continue
            }
            Err(e) => return Err(e.into()),
        };
        // buf是重复利用的，需要重置头部
        buf[..12].fill(0);
        match crate::handle::tun_tap::tun_handler::handle(
            context,
            &mut buf,
            len,
            &mut extend,
            &device,
            current_device.load(),
            &ip_route,
            #[cfg(feature = "ip_proxy")]
            &ip_proxy_map,
            &client_cipher,
            &server_cipher,
            &device_map,
            &compressor,
            allow_wire_guard,
        ) {
            Ok(_) => {}
            Err(e) => {
                log::warn!("tun/tap {:?}", e)
            }
        }
    }
    Ok(())
}
