//! Choose once at item creation. The reference backend never supplies block mappings.
#[derive(Default, Clone, Copy)]
pub struct Capabilities {
    pub handlers_supported: bool,
    pub block_device: bool,
    pub exclusive: bool,
    pub read_only: bool,
    pub verified_immutable_allocation: bool,
    pub raw_bytes: bool,
    pub passed_acceptance: bool,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    UserSpace,
    KernelRead,
}
impl Capabilities {
    pub fn route(self) -> Route {
        if self.handlers_supported
            && self.block_device
            && self.exclusive
            && self.read_only
            && self.verified_immutable_allocation
            && self.raw_bytes
            && self.passed_acceptance
        {
            Route::KernelRead
        } else {
            Route::UserSpace
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_condition_is_required() {
        for mask in 0..128 {
            let has = |bit| mask & (1 << bit) != 0;
            let caps = Capabilities {
                handlers_supported: has(0),
                block_device: has(1),
                exclusive: has(2),
                read_only: has(3),
                verified_immutable_allocation: has(4),
                raw_bytes: has(5),
                passed_acceptance: has(6),
            };
            assert_eq!(caps.route() == Route::KernelRead, mask == 127);
        }
    }
}
