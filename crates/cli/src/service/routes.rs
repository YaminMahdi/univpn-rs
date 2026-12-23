//! Which routes the tunnel needs, and adding them to the kernel.

use std::net::Ipv4Addr;

use futures_util::TryStreamExt as _;
use ipnet::Ipv4Net;
use rtnetlink::{
    Handle, RouteMessageBuilder,
    packet_route::route::{
        RouteAddress, RouteAttribute, RouteHeader, RouteMessage, RouteProtocol, RouteScope,
    },
};
use univpn_core::Failure;

/// Marks the routes as ours in the kernel. The number has no meaning beyond
/// not being taken by a well-known routing program.
const PROTOCOL: RouteProtocol = RouteProtocol::Other(117);

/// An IPv4 route of the main table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub network: Ipv4Net,
    pub interface: u32,
    pub via: Option<Ipv4Addr>,
    pub metric: u32,
}

impl Route {
    fn on(interface: u32, network: Ipv4Net) -> Self {
        Self {
            network,
            interface,
            via: None,
            metric: 0,
        }
    }

    fn message(&self) -> RouteMessage {
        let builder = RouteMessageBuilder::<Ipv4Addr>::new()
            .destination_prefix(self.network.network(), self.network.prefix_len())
            .output_interface(self.interface)
            .priority(self.metric)
            .protocol(PROTOCOL);
        match self.via {
            // `onlink`: the router stays reachable even when a tunnel route
            // covers its network.
            Some(via) => builder.gateway(via).onlink().build(),
            None => builder.scope(RouteScope::Link).build(),
        }
    }

    fn read(message: &RouteMessage) -> Option<Self> {
        let mut table = u32::from(message.header.table);
        let mut network = Ipv4Addr::UNSPECIFIED;
        let (mut interface, mut via, mut metric) = (None, None, 0);
        for attribute in &message.attributes {
            match attribute {
                RouteAttribute::Table(id) => table = *id,
                RouteAttribute::Destination(RouteAddress::Inet(address)) => network = *address,
                RouteAttribute::Gateway(RouteAddress::Inet(address)) => via = Some(*address),
                RouteAttribute::Oif(index) => interface = Some(*index),
                RouteAttribute::Priority(value) => metric = *value,
                _ => {}
            }
        }
        if table != u32::from(RouteHeader::RT_TABLE_MAIN) {
            return None;
        }
        Some(Self {
            network: Ipv4Net::new(network, message.header.destination_prefix_length).ok()?,
            interface: interface?,
            via,
            metric,
        })
    }
}

/// The IPv4 routes in the main table.
pub async fn current(handle: &Handle) -> Result<Vec<Route>, Failure> {
    let messages = messages(handle).await?;
    Ok(messages.iter().filter_map(Route::read).collect())
}

/// Removes what a service that was killed left behind. Its interface is gone,
/// but the way to the gateway isn't, and would be wrong in another network.
pub async fn remove_leftovers() -> Result<(), Failure> {
    let (connection, handle, _) = rtnetlink::new_connection().map_err(Failure::system)?;
    let connection = tokio::spawn(connection);
    for message in messages(&handle).await? {
        if message.header.protocol == PROTOCOL {
            // Gone already is as good.
            let _ = handle.route().del(message).execute().await;
        }
    }
    connection.abort();
    Ok(())
}

async fn messages(handle: &Handle) -> Result<Vec<RouteMessage>, Failure> {
    let all = RouteMessageBuilder::<Ipv4Addr>::new().build();
    handle
        .route()
        .get(all)
        .execute()
        .try_collect()
        .await
        .map_err(|error| Failure::system(format!("read the routes: {error}")))
}

/// How `address` is reached now, or `None` when it isn't reachable.
pub fn route_to(routes: &[Route], address: Ipv4Addr) -> Option<&Route> {
    routes
        .iter()
        .filter(|route| route.network.contains(&address))
        .max_by_key(|route| (route.network.prefix_len(), u32::MAX - route.metric))
}

/// The routes that send the gateway's networks through the tunnel.
///
/// `wanted` is `None` for all traffic. The kernel prefers the most specific
/// route, so local networks inside a wanted one stay local; with
/// `override_local` each is covered by two halves, which are more specific
/// than the network itself.
pub fn plan(
    tunnel: u32,
    wanted: Option<&[Ipv4Net]>,
    dns: &[Ipv4Addr],
    existing: &[Route],
    override_local: bool,
) -> Vec<Route> {
    let everything = [half(0), half(128)];
    let networks = wanted.unwrap_or(&everything);
    let local: Vec<_> = existing
        .iter()
        .filter(|route| route.interface != tunnel && route.network.prefix_len() > 0)
        .collect();
    let mut planned: Vec<Ipv4Net> = Vec::new();
    let mut add = |network: Ipv4Net| {
        if !planned.contains(&network) {
            planned.push(network);
        }
    };
    for network in networks {
        // An equal local network would hide or replace the user's own route.
        if !local.iter().any(|route| route.network == *network) {
            add(*network);
        }
    }
    if override_local && wanted.is_some() {
        for route in &local {
            let inside = networks
                .iter()
                .any(|network| network.contains(&route.network));
            if inside && let Ok(halves) = route.network.subnets(route.network.prefix_len() + 1) {
                halves.for_each(&mut add);
            }
        }
    }
    for server in dns {
        add(Ipv4Net::from(*server));
    }
    planned
        .into_iter()
        .map(|network| Route::on(tunnel, network))
        .collect()
}

fn half(first_octet: u8) -> Ipv4Net {
    Ipv4Net::new(Ipv4Addr::new(first_octet, 0, 0, 0), 1).expect("1 is a valid prefix length")
}

/// Adds a route, keeping an equal one that already exists. Returns whether it
/// is new and therefore ours to remove.
pub async fn add(handle: &Handle, route: &Route) -> Result<bool, Failure> {
    match handle.route().add(route.message()).execute().await {
        Ok(()) => Ok(true),
        Err(rtnetlink::Error::NetlinkError(error))
            if error.to_io().kind() == std::io::ErrorKind::AlreadyExists =>
        {
            Ok(false)
        }
        Err(error) => Err(Failure::system(format!(
            "add the route to {}: {error}",
            route.network
        ))),
    }
}

/// Removes a route added by [`add`]. A missing one is not an error: the
/// kernel drops routes when their interface goes away.
pub async fn remove(handle: &Handle, route: &Route) {
    let _ = handle.route().del(route.message()).execute().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    const TUNNEL: u32 = 9;

    fn net(text: &str) -> Ipv4Net {
        text.parse().unwrap()
    }

    fn existing() -> Vec<Route> {
        let mut default = Route::on(2, net("0.0.0.0/0"));
        default.via = Some(Ipv4Addr::new(192, 168, 10, 1));
        default.metric = 100;
        vec![
            default,
            Route::on(2, net("192.168.10.0/24")),
            Route::on(3, net("172.17.0.0/16")),
        ]
    }

    fn networks(routes: &[Route]) -> Vec<String> {
        routes
            .iter()
            .map(|route| route.network.to_string())
            .collect()
    }

    #[test]
    fn local_networks_stay_local_unless_overridden() {
        let wanted = [net("172.16.0.0/12"), net("192.168.10.0/24")];
        let kept = plan(TUNNEL, Some(&wanted), &[], &existing(), false);
        assert_eq!(networks(&kept), ["172.16.0.0/12"]);
        let overridden = plan(TUNNEL, Some(&wanted), &[], &existing(), true);
        assert_eq!(
            networks(&overridden),
            [
                "172.16.0.0/12",
                "192.168.10.0/25",
                "192.168.10.128/25",
                "172.17.0.0/17",
                "172.17.128.0/17"
            ]
        );
    }

    #[test]
    fn all_traffic_keeps_the_default_route_untouched() {
        let dns = [Ipv4Addr::new(198, 18, 0, 53)];
        let routes = plan(TUNNEL, None, &dns, &existing(), true);
        assert_eq!(
            networks(&routes),
            ["0.0.0.0/1", "128.0.0.0/1", "198.18.0.53/32"]
        );
    }

    #[test]
    fn the_most_specific_route_wins_then_the_lowest_metric() {
        let mut routes = existing();
        let mut slow = routes[1].clone();
        (slow.metric, slow.interface) = (600, 4);
        routes.insert(0, slow);
        let find = |ip: [u8; 4]| route_to(&routes, ip.into()).map(|route| route.interface);
        assert_eq!(find([192, 168, 10, 7]), Some(2));
        assert_eq!(find([172, 17, 0, 2]), Some(3));
        assert_eq!(
            route_to(&routes, [203, 0, 113, 1].into())
                .unwrap()
                .via
                .unwrap()
                .octets(),
            [192, 168, 10, 1]
        );
    }
}
