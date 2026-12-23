//! The tunnel interface with its address, routes and name servers.

use std::net::{IpAddr, Ipv4Addr};

use ipnet::Ipv4Net;
use rtnetlink::Handle;
use tokio::task::JoinHandle;
use tun_rs::{AsyncDevice, DeviceBuilder};
use univpn_core::{Failure, wire::Network};

use super::{dns::Dns, routes};

pub const INTERFACE: &str = "univpn0";
/// Leaves room for the frame header, TLS and TCP inside a 1500-byte packet.
pub const MTU: u16 = 1300;

/// The computer's network changes for one connection. Call
/// [`close`](Self::close) to undo them.
pub struct TunnelNetwork {
    pub device: AsyncDevice,
    pub routes: Vec<Ipv4Net>,
    dns: Dns,
    handle: Handle,
    /// The way to the gateway outside the tunnel, when we added one.
    bypass: Option<routes::Route>,
    connection: JoinHandle<()>,
}

impl TunnelNetwork {
    pub async fn open(
        gateway: IpAddr,
        network: &Network,
        override_local: bool,
    ) -> Result<Self, Failure> {
        let device = DeviceBuilder::new()
            .name(INTERFACE)
            .ipv4(network.address.addr(), network.address.prefix_len(), None)
            .mtu(MTU)
            .build_async()
            .map_err(|error| {
                Failure::system(format!("create the {INTERFACE} interface: {error}"))
            })?;
        let index = device
            .if_index()
            .map_err(|error| Failure::system(format!("read the {INTERFACE} interface: {error}")))?;
        let (connection, handle, _) = rtnetlink::new_connection().map_err(Failure::system)?;
        let connection = tokio::spawn(connection);
        // Built first so that an error below still cleans up through `close`.
        let mut this = Self {
            device,
            routes: Vec::new(),
            dns: Dns::apply(INTERFACE, &[], "").await?,
            handle,
            bypass: None,
            connection,
        };
        match this
            .configure(index, gateway, network, override_local)
            .await
        {
            Ok(()) => Ok(this),
            Err(failure) => {
                this.close().await;
                Err(failure)
            }
        }
    }

    async fn configure(
        &mut self,
        index: u32,
        gateway: IpAddr,
        network: &Network,
        override_local: bool,
    ) -> Result<(), Failure> {
        let existing = routes::current(&self.handle).await?;
        // Pin the gateway to its present path before any tunnel route can
        // capture it.
        if let IpAddr::V4(gateway) = gateway
            && let Some(path) = routes::route_to(&existing, gateway)
        {
            let bypass = routes::Route {
                network: Ipv4Net::from(gateway),
                metric: 0,
                ..path.clone()
            };
            if routes::add(&self.handle, &bypass).await? {
                self.bypass = Some(bypass);
            }
        }
        let planned = routes::plan(
            index,
            network.routes.as_deref(),
            &network.dns,
            &existing,
            override_local,
        );
        for route in planned {
            routes::add(&self.handle, &route).await?;
            self.routes.push(route.network);
        }
        self.dns = Dns::apply(INTERFACE, &network.dns, &network.domain).await?;
        Ok(())
    }

    /// Restores what another program may have changed. Returns whether it had.
    pub fn keep(&self) -> Result<bool, Failure> {
        self.dns.keep()
    }

    /// Takes the interface down; the kernel drops its routes with it.
    pub async fn close(self) {
        if let Some(bypass) = &self.bypass {
            routes::remove(&self.handle, bypass).await;
        }
        drop(self.dns);
        drop(self.device);
        self.connection.abort();
    }
}

/// The networks of `routes` as shown to people: name servers are listed apart.
pub fn visible_routes(routes: &[Ipv4Net], dns: &[Ipv4Addr]) -> Vec<Ipv4Net> {
    routes
        .iter()
        .filter(|route| !(route.prefix_len() == 32 && dns.contains(&route.addr())))
        .copied()
        .collect()
}
