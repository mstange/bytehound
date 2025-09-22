use crate::data::CodePointer;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Frame {
    address: CodePointer,
}

impl Frame {
    #[inline]
    pub fn new_unknown(address: CodePointer) -> Frame {
        Frame { address }
    }

    #[inline]
    pub fn address(&self) -> CodePointer {
        self.address
    }
}
