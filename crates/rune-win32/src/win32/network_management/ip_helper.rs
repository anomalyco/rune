//! Bindings extracted from `windows-sys` 0.61.2.

crate::link::link!("iphlpapi.dll" "system" {
    pub fn CancelMibChangeNotify2(notificationhandle: crate::Win32::Foundation::HANDLE) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn FreeMibTable(memory: *const ::core::ffi::c_void);
    pub fn GetBestInterfaceEx(pdestaddr: *const crate::Win32::Networking::WinSock::SOCKADDR, pdwbestifindex: *mut u32) -> u32;
    pub fn GetBestRoute2(interfaceluid: *const crate::Win32::NetworkManagement::Ndis::NET_LUID_LH, interfaceindex: u32, sourceaddress: *const crate::Win32::Networking::WinSock::SOCKADDR_INET, destinationaddress: *const crate::Win32::Networking::WinSock::SOCKADDR_INET, addresssortoptions: u32, bestroute: *mut MIB_IPFORWARD_ROW2, bestsourceaddress: *mut crate::Win32::Networking::WinSock::SOCKADDR_INET) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn GetIfEntry2(row: *mut MIB_IF_ROW2) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn GetUnicastIpAddressTable(family: crate::Win32::Networking::WinSock::ADDRESS_FAMILY, table: *mut *mut MIB_UNICASTIPADDRESS_TABLE) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn NotifyIpInterfaceChange(family: crate::Win32::Networking::WinSock::ADDRESS_FAMILY, callback: PIPINTERFACE_CHANGE_CALLBACK, callercontext: *const ::core::ffi::c_void, initialnotification: bool, notificationhandle: *mut crate::Win32::Foundation::HANDLE) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn NotifyRouteChange2(addressfamily: crate::Win32::Networking::WinSock::ADDRESS_FAMILY, callback: PIPFORWARD_CHANGE_CALLBACK, callercontext: *const ::core::ffi::c_void, initialnotification: bool, notificationhandle: *mut crate::Win32::Foundation::HANDLE) -> crate::Win32::Foundation::WIN32_ERROR;
    pub fn NotifyUnicastIpAddressChange(family: crate::Win32::Networking::WinSock::ADDRESS_FAMILY, callback: PUNICAST_IPADDRESS_CHANGE_CALLBACK, callercontext: *const ::core::ffi::c_void, initialnotification: bool, notificationhandle: *mut crate::Win32::Foundation::HANDLE) -> crate::Win32::Foundation::WIN32_ERROR;
});

pub type MIB_NOTIFICATION_TYPE = i32;
pub type PIPFORWARD_CHANGE_CALLBACK = Option<unsafe extern "system" fn(callercontext: *const ::core::ffi::c_void, row: *const MIB_IPFORWARD_ROW2, notificationtype: MIB_NOTIFICATION_TYPE)>;
pub type PIPINTERFACE_CHANGE_CALLBACK = Option<unsafe extern "system" fn(callercontext: *const ::core::ffi::c_void, row: *const MIB_IPINTERFACE_ROW, notificationtype: MIB_NOTIFICATION_TYPE)>;
pub type PUNICAST_IPADDRESS_CHANGE_CALLBACK = Option<unsafe extern "system" fn(callercontext: *const ::core::ffi::c_void, row: *const MIB_UNICASTIPADDRESS_ROW, notificationtype: MIB_NOTIFICATION_TYPE)>;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MIB_UNICASTIPADDRESS_ROW {
    pub Address: crate::Win32::Networking::WinSock::SOCKADDR_INET,
    pub InterfaceLuid: crate::Win32::NetworkManagement::Ndis::NET_LUID_LH,
    pub InterfaceIndex: u32,
    pub PrefixOrigin: i32,
    pub SuffixOrigin: i32,
    pub ValidLifetime: u32,
    pub PreferredLifetime: u32,
    pub OnLinkPrefixLength: u8,
    pub SkipAsSource: bool,
    pub DadState: i32,
    pub ScopeId: crate::Win32::Networking::WinSock::SCOPE_ID,
    pub CreationTimeStamp: i64,
}

impl Default for MIB_UNICASTIPADDRESS_ROW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MIB_UNICASTIPADDRESS_TABLE {
    pub NumEntries: u32,
    pub Table: [MIB_UNICASTIPADDRESS_ROW; 1],
}

impl Default for MIB_UNICASTIPADDRESS_TABLE {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IP_ADDRESS_PREFIX {
    pub Prefix: crate::Win32::Networking::WinSock::SOCKADDR_INET,
    pub PrefixLength: u8,
}

impl Default for IP_ADDRESS_PREFIX {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MIB_IF_ROW2 {
    pub InterfaceLuid: crate::Win32::NetworkManagement::Ndis::NET_LUID_LH,
    pub InterfaceIndex: u32,
    pub InterfaceGuid: crate::core::GUID,
    pub Alias: [u16; 257],
    pub Description: [u16; 257],
    pub PhysicalAddressLength: u32,
    pub PhysicalAddress: [u8; 32],
    pub PermanentPhysicalAddress: [u8; 32],
    pub Mtu: u32,
    pub Type: u32,
    pub TunnelType: crate::Win32::NetworkManagement::Ndis::TUNNEL_TYPE,
    pub MediaType: crate::Win32::NetworkManagement::Ndis::NDIS_MEDIUM,
    pub PhysicalMediumType: crate::Win32::NetworkManagement::Ndis::NDIS_PHYSICAL_MEDIUM,
    pub AccessType: crate::Win32::NetworkManagement::Ndis::NET_IF_ACCESS_TYPE,
    pub DirectionType: crate::Win32::NetworkManagement::Ndis::NET_IF_DIRECTION_TYPE,
    pub InterfaceAndOperStatusFlags: MIB_IF_ROW2_0,
    pub OperStatus: crate::Win32::NetworkManagement::Ndis::IF_OPER_STATUS,
    pub AdminStatus: crate::Win32::NetworkManagement::Ndis::NET_IF_ADMIN_STATUS,
    pub MediaConnectState: crate::Win32::NetworkManagement::Ndis::NET_IF_MEDIA_CONNECT_STATE,
    pub NetworkGuid: crate::core::GUID,
    pub ConnectionType: crate::Win32::NetworkManagement::Ndis::NET_IF_CONNECTION_TYPE,
    pub TransmitLinkSpeed: u64,
    pub ReceiveLinkSpeed: u64,
    pub InOctets: u64,
    pub InUcastPkts: u64,
    pub InNUcastPkts: u64,
    pub InDiscards: u64,
    pub InErrors: u64,
    pub InUnknownProtos: u64,
    pub InUcastOctets: u64,
    pub InMulticastOctets: u64,
    pub InBroadcastOctets: u64,
    pub OutOctets: u64,
    pub OutUcastPkts: u64,
    pub OutNUcastPkts: u64,
    pub OutDiscards: u64,
    pub OutErrors: u64,
    pub OutUcastOctets: u64,
    pub OutMulticastOctets: u64,
    pub OutBroadcastOctets: u64,
    pub OutQLen: u64,
}

impl Default for MIB_IF_ROW2 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MIB_IF_ROW2_0 {
    pub _bitfield: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MIB_IPFORWARD_ROW2 {
    pub InterfaceLuid: crate::Win32::NetworkManagement::Ndis::NET_LUID_LH,
    pub InterfaceIndex: u32,
    pub DestinationPrefix: IP_ADDRESS_PREFIX,
    pub NextHop: crate::Win32::Networking::WinSock::SOCKADDR_INET,
    pub SitePrefixLength: u8,
    pub ValidLifetime: u32,
    pub PreferredLifetime: u32,
    pub Metric: u32,
    pub Protocol: crate::Win32::Networking::WinSock::NL_ROUTE_PROTOCOL,
    pub Loopback: bool,
    pub AutoconfigureAddress: bool,
    pub Publish: bool,
    pub Immortal: bool,
    pub Age: u32,
    pub Origin: crate::Win32::Networking::WinSock::NL_ROUTE_ORIGIN,
}

impl Default for MIB_IPFORWARD_ROW2 {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MIB_IPINTERFACE_ROW {
    pub Family: crate::Win32::Networking::WinSock::ADDRESS_FAMILY,
    pub InterfaceLuid: crate::Win32::NetworkManagement::Ndis::NET_LUID_LH,
    pub InterfaceIndex: u32,
    pub MaxReassemblySize: u32,
    pub InterfaceIdentifier: u64,
    pub MinRouterAdvertisementInterval: u32,
    pub MaxRouterAdvertisementInterval: u32,
    pub AdvertisingEnabled: bool,
    pub ForwardingEnabled: bool,
    pub WeakHostSend: bool,
    pub WeakHostReceive: bool,
    pub UseAutomaticMetric: bool,
    pub UseNeighborUnreachabilityDetection: bool,
    pub ManagedAddressConfigurationSupported: bool,
    pub OtherStatefulConfigurationSupported: bool,
    pub AdvertiseDefaultRoute: bool,
    pub RouterDiscoveryBehavior: crate::Win32::Networking::WinSock::NL_ROUTER_DISCOVERY_BEHAVIOR,
    pub DadTransmits: u32,
    pub BaseReachableTime: u32,
    pub RetransmitTime: u32,
    pub PathMtuDiscoveryTimeout: u32,
    pub LinkLocalAddressBehavior: crate::Win32::Networking::WinSock::NL_LINK_LOCAL_ADDRESS_BEHAVIOR,
    pub LinkLocalAddressTimeout: u32,
    pub ZoneIndices: [u32; 16],
    pub SitePrefixLength: u32,
    pub Metric: u32,
    pub NlMtu: u32,
    pub Connected: bool,
    pub SupportsWakeUpPatterns: bool,
    pub SupportsNeighborDiscovery: bool,
    pub SupportsRouterDiscovery: bool,
    pub ReachableTime: u32,
    pub TransmitOffload: crate::Win32::Networking::WinSock::NL_INTERFACE_OFFLOAD_ROD,
    pub ReceiveOffload: crate::Win32::Networking::WinSock::NL_INTERFACE_OFFLOAD_ROD,
    pub DisableDefaultRoutes: bool,
}

impl Default for MIB_IPINTERFACE_ROW {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}
