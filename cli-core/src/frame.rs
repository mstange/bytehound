use crate::data::CodePointer;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Frame {
    address: CodePointer,
    count: u64,
}

impl Frame {
    #[inline]
    pub fn new_unknown(address: CodePointer) -> Frame {
        Frame {
            address,
            count: 0,
        }
    }

    #[inline]
    pub fn address(&self) -> CodePointer {
        self.address
    }

    #[inline]
    pub fn count(&self) -> u64 {
        self.count
    }

    #[inline]
    pub fn increment_count(&mut self, value: u64) {
        self.count += value;
    }
}
