//! Bindings extracted from `windows-sys` 0.61.2.

pub type IF_OPER_STATUS = i32;
pub type NDIS_MEDIUM = i32;
pub type NDIS_PHYSICAL_MEDIUM = i32;
pub type NET_IF_ACCESS_TYPE = i32;
pub type NET_IF_ADMIN_STATUS = i32;
pub type NET_IF_CONNECTION_TYPE = i32;
pub type NET_IF_DIRECTION_TYPE = i32;
pub type NET_IF_MEDIA_CONNECT_STATE = i32;
pub type TUNNEL_TYPE = i32;

pub const IfOperStatusUp: IF_OPER_STATUS = 1i32;
pub const MediaConnectStateConnected: NET_IF_MEDIA_CONNECT_STATE = 1i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub union NET_LUID_LH {
    pub Value: u64,
    pub Info: NET_LUID_LH_0,
}

impl Default for NET_LUID_LH {
    fn default() -> Self {
        unsafe { ::core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct NET_LUID_LH_0 {
    pub _bitfield: u64,
}
