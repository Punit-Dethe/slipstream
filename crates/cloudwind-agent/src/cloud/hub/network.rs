//! Route/address notifications share the socket worker's wait.
#[cfg(unix)]
mod unix {
    use std::{
        io,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        sync::{
            atomic::{AtomicU64, Ordering::Relaxed},
            Arc,
        },
    };

    use mio::{unix::SourceFd, Interest, Registry, Token};

    pub(in crate::cloud::hub) const TOKEN: Token = Token(2);

    pub(in crate::cloud::hub) struct Notifications {
        fd: OwnedFd,
        sequence: Arc<AtomicU64>,
    }

    impl Notifications {
        pub fn watch(registry: &Registry, sequence: Arc<AtomicU64>) -> io::Result<Self> {
            let fd = route_socket()?;
            registry.register(&mut SourceFd(&fd.as_raw_fd()), TOKEN, Interest::READABLE)?;
            Ok(Self { fd, sequence })
        }

        pub fn changed(&mut self) {
            let mut bytes = [0u8; 1024];
            let mut changed = false;
            loop {
                // Only notification type matters. Discard the remainder of long messages.
                let size = unsafe {
                    libc::recv(
                        self.fd.as_raw_fd(),
                        bytes.as_mut_ptr().cast(),
                        bytes.len(),
                        0,
                    )
                };
                if size <= 0 {
                    if size < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                #[cfg(target_os = "linux")]
                {
                    changed = true;
                }
                #[cfg(target_os = "macos")]
                if size >= 4 {
                    changed |= matches!(
                        i32::from(bytes[3]),
                        libc::RTM_IFINFO
                            | libc::RTM_IFINFO2
                            | libc::RTM_NEWADDR
                            | libc::RTM_DELADDR
                    );
                }
            }
            if changed {
                self.sequence.fetch_add(1, Relaxed);
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn route_socket() -> io::Result<OwnedFd> {
        let fd = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                libc::NETLINK_ROUTE,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // The kernel assigns the port ID for this socket, independently of any other watcher.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        address.nl_groups = (libc::RTMGRP_LINK
            | libc::RTMGRP_IPV4_IFADDR
            | libc::RTMGRP_IPV6_IFADDR
            | libc::RTMGRP_IPV4_ROUTE
            | libc::RTMGRP_IPV6_ROUTE) as u32;
        let result = unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&address as *const libc::sockaddr_nl).cast(),
                size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(fd)
    }

    #[cfg(target_os = "macos")]
    fn route_socket() -> io::Result<OwnedFd> {
        let fd = unsafe { libc::socket(libc::PF_ROUTE, libc::SOCK_RAW, libc::AF_UNSPEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0
            || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(fd)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn route_socket() -> io::Result<OwnedFd> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(unix)]
pub(super) use unix::{Notifications, TOKEN};

#[cfg(windows)]
mod windows {
    use std::{ffi::c_void, ptr, sync::Arc};

    use windows_sys::Win32::{
        Foundation::HANDLE,
        NetworkManagement::IpHelper::{
            CancelMibChangeNotify2, NotifyIpInterfaceChange, NotifyRouteChange2,
            NotifyUnicastIpAddressChange, MIB_IPFORWARD_ROW2, MIB_IPINTERFACE_ROW,
            MibParameterNotification, MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW,
        },
        Networking::WinSock::AF_UNSPEC,
        System::Power::{
            PowerRegisterSuspendResumeNotification, PowerUnregisterSuspendResumeNotification,
            DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS,
        },
        UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC},
    };

    use crate::cloud::hub::Socket;

    pub(in crate::cloud::hub) struct Notifications {
        socket: Arc<Socket>,
        network: [HANDLE; 3],
        power: HANDLE,
    }

    impl Notifications {
        pub fn watch(socket: &Arc<Socket>) -> Self {
            let mut network = [ptr::null_mut(); 3];
            let mut power = ptr::null_mut();
            let context = Arc::as_ptr(socket).cast::<c_void>();
            let mut power_callback = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
                Callback: Some(resumed),
                Context: context.cast_mut(),
            };
            // The registration context outlives every callback. Drop cancels these
            // registrations on the socket thread, never inside a callback.
            unsafe {
                NotifyIpInterfaceChange(
                    AF_UNSPEC,
                    Some(interface),
                    context,
                    false,
                    &mut network[0],
                );
                NotifyUnicastIpAddressChange(
                    AF_UNSPEC,
                    Some(address),
                    context,
                    false,
                    &mut network[1],
                );
                NotifyRouteChange2(AF_UNSPEC, Some(route), context, false, &mut network[2]);
                PowerRegisterSuspendResumeNotification(
                    DEVICE_NOTIFY_CALLBACK,
                    (&mut power_callback as *mut DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS).cast(),
                    &mut power,
                );
            }
            Self {
                socket: socket.clone(),
                network,
                power,
            }
        }
    }

    impl Drop for Notifications {
        fn drop(&mut self) {
            let mut deregistered = true;
            for handle in self.network.into_iter().filter(|handle| !handle.is_null()) {
                deregistered &= unsafe { CancelMibChangeNotify2(handle) } == 0;
            }
            if !self.power.is_null() {
                deregistered &=
                    unsafe { PowerUnregisterSuspendResumeNotification(self.power as isize) } == 0;
            }
            if !deregistered {
                // An OS registration that cannot be removed may still use its context.
                std::mem::forget(self.socket.clone());
            }
        }
    }

    /// Routers renew lifetimes and metrics every few minutes. Only what comes and goes matters.
    unsafe fn changed(context: *const c_void, kind: MIB_NOTIFICATION_TYPE) {
        if kind != MibParameterNotification {
            (&*context.cast::<Socket>()).reconnect();
        }
    }

    unsafe extern "system" fn interface(
        context: *const c_void,
        _: *const MIB_IPINTERFACE_ROW,
        kind: MIB_NOTIFICATION_TYPE,
    ) {
        changed(context, kind);
    }

    unsafe extern "system" fn address(
        context: *const c_void,
        _: *const MIB_UNICASTIPADDRESS_ROW,
        kind: MIB_NOTIFICATION_TYPE,
    ) {
        changed(context, kind);
    }

    unsafe extern "system" fn route(
        context: *const c_void,
        row: *const MIB_IPFORWARD_ROW2,
        kind: MIB_NOTIFICATION_TYPE,
    ) {
        if !row.is_null() && (*row).DestinationPrefix.PrefixLength == 0 {
            changed(context, kind);
        }
    }

    unsafe extern "system" fn resumed(context: *const c_void, event: u32, _: *const c_void) -> u32 {
        if event == PBT_APMRESUMEAUTOMATIC {
            (&*context.cast::<Socket>()).reconnect();
        }
        0
    }
}

#[cfg(windows)]
pub(super) use windows::Notifications;
