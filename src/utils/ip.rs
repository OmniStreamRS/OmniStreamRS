use local_ip_address::list_afinet_netifas;
use std::net::Ipv4Addr;

const LOOPBACK_IP: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);

/// 获取指定接口名称的第一个 IPv4 地址（如 "eth0", "en0"）
pub fn get_ipv4_by_interface_name(iface_name: &str) -> Ipv4Addr {
    if let Ok(interfaces) = list_afinet_netifas() {
        for (name, ip) in interfaces {
            if name == iface_name {
                if let std::net::IpAddr::V4(ipv4) = ip {
                    return ipv4;
                }
            }
        }
    }
    LOOPBACK_IP
}
