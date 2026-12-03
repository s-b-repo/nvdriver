//! Bounds-checked borrowed GR netlist catalog, matching original032983's
//! first matching id lookup. Decoding, selected-firmware provenance and Falcon
//! authentication remain separate. Header word0 is deliberately uninterpreted.
#[derive(Clone, Copy)]
pub struct Limits {
    pub max_bytes: usize,
    pub max_regions: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Header,
    Budget,
    RegionBounds,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region<'a> {
    pub id: u32,
    pub offset: u32,
    pub bytes: &'a [u8],
}
pub struct Netlist<'a> {
    bytes: &'a [u8],
    count: u32,
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    crate::le::u32(bytes, offset)
}
impl<'a> Netlist<'a> {
    pub fn parse(bytes: &'a [u8], limits: Limits) -> Result<Self, Error> {
        if bytes.len() > limits.max_bytes {
            return Err(Error::Budget);
        }
        if bytes.len() < 8 {
            return Err(Error::Header);
        }
        let count = word(bytes, 4);
        if count > limits.max_regions {
            return Err(Error::Budget);
        }
        let header = (count as usize)
            .checked_mul(12)
            .and_then(|n| n.checked_add(8))
            .ok_or(Error::Header)?;
        if header > bytes.len() {
            return Err(Error::Header);
        }
        for index in 0..count as usize {
            let entry = 8 + index * 12;
            let size = word(bytes, entry + 4) as usize;
            let offset = word(bytes, entry + 8) as usize;
            if offset.checked_add(size).is_none_or(|end| end > bytes.len()) {
                return Err(Error::RegionBounds);
            }
        }
        Ok(Self { bytes, count })
    }
    pub fn header_word0(&self) -> u32 {
        word(self.bytes, 0)
    }
    pub fn region_count(&self) -> u32 {
        self.count
    }
    pub fn regions(&self) -> impl Iterator<Item = Region<'a>> + '_ {
        (0..self.count as usize).map(|index| {
            let entry = 8 + index * 12;
            let size = word(self.bytes, entry + 4) as usize;
            let offset = word(self.bytes, entry + 8);
            Region {
                id: word(self.bytes, entry),
                offset,
                bytes: &self.bytes[offset as usize..offset as usize + size],
            }
        })
    }
    /// Original032983 returns the first matching id, including duplicate ids.
    /// Absence corresponds to its executed0xffff status, not a null region.
    pub fn get(&self, id: u32) -> Option<Region<'a>> {
        self.regions().find(|region| region.id == id)
    }
}
