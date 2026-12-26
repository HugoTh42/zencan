use core::{
    cell::RefCell,
    convert::Infallible,
    future::Future,
    pin::{pin, Pin},
    task::Context,
};

use crate::object_dict::{find_object, ODEntry, ObjectAccess};
use futures::{pending, task::noop_waker_ref};

use defmt_or_log::{debug, warn};

/// Specifies the types of nodes which can be serialized to persistent storage
#[derive(Debug, Copy, Clone, PartialEq)]
#[repr(u8)]
pub enum NodeType {
    /// A node containing a saved sub-object value
    ObjectValue = 1,
    /// An unrecognized node type
    Unknown,
}

impl NodeType {
    /// Create a `NodeType` from an ID byte
    pub fn from_byte(b: u8) -> Self {
        match b {
            1 => Self::ObjectValue,
            _ => Self::Unknown,
        }
    }
}

async fn write_bytes(bytes: &[u8], reg: &RefCell<u8>) {
    for b in bytes {
        *reg.borrow_mut() = *b;
        pending!()
    }
}

async fn serialize_object(index: u16, object: &dyn ObjectAccess, sub: u8, reg: &RefCell<u8>) {
    // Unwrap safety: This can only fail if the sub doesn't exist, and we already
    // checked for that above
    let data_size = object.read_size(sub).unwrap() as u16;
    // Serialized node size is the variable length object data, plus node type (u8), index (u16), and sub index (u8)
    let node_size = data_size + 4;

    write_bytes(&node_size.to_le_bytes(), reg).await;
    write_bytes(&[NodeType::ObjectValue as u8], reg).await;
    write_bytes(&index.to_le_bytes(), reg).await;
    write_bytes(&[sub], reg).await;

    const CHUNK_SIZE: usize = 32;
    let mut buf = [0u8; CHUNK_SIZE];
    let mut read_pos = 0;
    loop {
        // Note: returned read_len is not checked, on purpose. We already committed above to writing
        // a certain number of bytes, and we must write them. This is fine for fields which are
        // shorter than CHUNK_SIZE. This is a problem for fields which are larger than CHUNK_SIZE,
        // and can lead to "torn reads", where different chunks come from different values because
        // the value changed between the two chunks. This is only a problem for large fields which
        // can be modified on a different thread than `Node::process()` is called. Fixing it
        // requires an object locking mechanism, which may be worth considering in the future.
        let chunk_len = (data_size as usize - read_pos).min(CHUNK_SIZE);
        let chunk = &mut buf[..chunk_len];
        object.read(sub, read_pos, chunk).unwrap();
        read_pos += chunk_len;
        write_bytes(chunk, reg).await;
        if read_pos >= data_size as usize {
            break;
        }
    }
}

async fn serialize_sm<'a>(objects: &'a [ODEntry<'a>], reg: &RefCell<u8>) {
    for entry in objects {
        let index = entry.index;
        let object = entry.object;
        let max_sub = object.max_sub_number();

        for sub in 0..max_sub + 1 {
            let info = object.sub_info(sub);
            // On a record, some subs may not be present. Just skip these.
            if info.is_err() {
                continue;
            }
            let info = info.unwrap();
            if !info.persist {
                continue;
            }
            serialize_object(index, object, sub, reg).await;
        }
    }
}

pub fn serialized_size<'a>(objects: &'a [ODEntry<'a>]) -> usize {
    const OVERHEAD_SIZE: usize = 6;
    let mut size = 0;
    for entry in objects {
        let object = entry.object;
        let max_sub = object.max_sub_number();
        for sub in 0..max_sub + 1 {
            let info = object.sub_info(sub);
            // On a record, some subs may not be present. Just skip these.
            if info.is_err() {
                continue;
            }
            let info = info.unwrap();
            if !info.persist {
                continue;
            }
            // Unwrap safety: This can only fail if the sub doesn't exist, and we already
            // checked for that above
            let data_size = object.read_size(sub).unwrap();
            // Serialized node size is the variable length object data, plus node type (u8),
            // index (u16), and sub index (u8), plus a length header (u16)
            size += data_size + OVERHEAD_SIZE;
        }
    }

    size
}

struct PersistSerializer<'a, 'b, F: Future> {
    f: Pin<&'a mut F>,
    reg: &'b RefCell<u8>,
}

impl<'a, 'b, F: Future> PersistSerializer<'a, 'b, F> {
    pub fn new(f: Pin<&'a mut F>, reg: &'b RefCell<u8>) -> Self {
        Self { f, reg }
    }
}

impl<F: Future> embedded_io::ErrorType for PersistSerializer<'_, '_, F> {
    type Error = Infallible;
}

impl<F: Future> embedded_io::Read for PersistSerializer<'_, '_, F> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Infallible> {
        let mut cx = Context::from_waker(noop_waker_ref());

        let mut pos = 0;
        loop {
            if pos >= buf.len() {
                return Ok(pos);
            }

            match self.f.as_mut().poll(&mut cx) {
                core::task::Poll::Ready(_) => return Ok(pos),
                core::task::Poll::Pending => {
                    buf[pos] = *self.reg.borrow();
                    pos += 1;
                }
            }
        }
    }
}

/// Serialize node data
pub fn serialize<'a>(
    objects: &'a [ODEntry<'a>],
    callback: &mut dyn FnMut(&mut dyn embedded_io::Read<Error = Infallible>, usize),
) {
    let reg = RefCell::new(0);
    let size = serialized_size(objects);
    let fut = pin!(serialize_sm(objects, &reg));
    let mut serializer = PersistSerializer::new(fut, &reg);
    callback(&mut serializer, size)
}

/// Error which can be returned while reading persisted data
pub enum PersistReadError {
    /// Not enough bytes were present to construct the node
    NodeLengthShort,
}

/// The data for an ObjectValue node
#[derive(Debug, PartialEq)]
pub struct ObjectValue<'a> {
    /// The object index this value belongs to
    pub index: u16,
    /// The sub-object index this value belongs to
    pub sub: u8,
    /// The raw bytes to be restored to the sub object
    pub data: &'a [u8],
}

/// A reference to a single node within a slice of serialized data
///
/// Returned by the PersistNodeReader iterator.
#[derive(Debug, PartialEq)]
pub enum PersistNodeRef<'a> {
    /// A saved value for a sub-object
    ObjectValue(ObjectValue<'a>),
    /// An unrecognized node type was encountered. Either the serialized data is malformed, or
    /// perhaps it was written with a future version of code that supports more node types
    ///
    /// The bytes of the node are stored in the contained slice, including the node type in the
    /// first byte
    Unknown(&'a [u8]),
}

impl<'a> PersistNodeRef<'a> {
    /// Create a PersistNodeRef from a slice of bytes
    pub fn from_slice(data: &'a [u8]) -> Result<Self, PersistReadError> {
        if data.is_empty() {
            return Err(PersistReadError::NodeLengthShort);
        }

        match NodeType::from_byte(data[0]) {
            NodeType::ObjectValue => {
                // The value may be empty, as a string can be
                if data.len() < 4 {
                    return Err(PersistReadError::NodeLengthShort);
                }
                Ok(Self::ObjectValue(ObjectValue {
                    index: u16::from_le_bytes(data[1..3].try_into().unwrap()),
                    sub: data[3],
                    data: &data[4..],
                }))
            }
            NodeType::Unknown => Ok(PersistNodeRef::Unknown(data)),
        }
    }
}

/// Read serialized object data from a slice of bytes
///
/// PersistNodeReader provides an Iterator of PersistNodeRef objects, representing all of the nodes
/// stored in the slice
struct PersistNodeReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> PersistNodeReader<'a> {
    /// Instantiate a PersistNodeReader from a slice of serialized data
    pub fn new(data: &'a [u8]) -> Self {
        Self { buf: data, pos: 0 }
    }
}

impl<'a> Iterator for PersistNodeReader<'a> {
    type Item = PersistNodeRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.buf.len() - self.pos < 2 {
            return None;
        }
        let length = u16::from_le_bytes(self.buf[self.pos..self.pos + 2].try_into().unwrap());
        self.pos += 2;
        let node_slice = &self.buf[self.pos..self.pos + length as usize];
        self.pos += length as usize;

        PersistNodeRef::from_slice(node_slice).ok()
    }
}

/// Load values of objects previously persisted in serialized format with limited range
///
/// All saved objects where `start_index <= saved object index <= end_index` will be restored to the
/// object dictionary. Saved objects outside this range will be dropped.
///
/// # Arguments
/// - `od`: The object dictionary where objects will be updated
/// - `stored_data`: A slice of bytes, as previously provided to the store_objects callback.
/// - 'start_index
pub fn restore_stored_objects_ranged(
    od: &[ODEntry],
    stored_data: &[u8],
    start_index: u16,
    end_index: u16,
) {
    // The count of a PDO mapping object is stored before its entries, but the entries can only be
    // written while the count is 0. Write 0 in its place, and the stored count once the entries of
    // that object are restored.
    let mut pending_count: Option<(u16, &[u8])> = None;
    let reader = PersistNodeReader::new(stored_data);
    for item in reader {
        match item {
            PersistNodeRef::ObjectValue(restore) => {
                if restore.index < start_index || restore.index > end_index {
                    continue;
                }
                if pending_count.is_some_and(|(index, _)| index != restore.index) {
                    write_pending_count(od, pending_count.take());
                }
                if let Some(obj) = find_object(od, restore.index) {
                    if let Ok(_sub_info) = obj.sub_info(restore.sub) {
                        debug!(
                            "Restoring 0x{:x}sub{} with {:?}",
                            restore.index, restore.sub, restore.data
                        );
                        let data = if restore.sub == 0 && is_pdo_mapping_index(restore.index) {
                            pending_count = Some((restore.index, restore.data));
                            &[0][..]
                        } else {
                            restore.data
                        };
                        if let Err(abort_code) = obj.write(restore.sub, data) {
                            warn!(
                                "Error restoring object 0x{:x}sub{}: {:x}",
                                restore.index, restore.sub, abort_code as u32
                            );
                            // The entry of a PDO mapping keeps the value it had, which is not the
                            // one the stored count is for: leave the count at 0. An entry stored as
                            // 0 was not set, and is always refused.
                            if is_pdo_mapping_index(restore.index) && restore.data != [0; 4] {
                                pending_count = None;
                            }
                        }
                    } else {
                        warn!(
                            "Saved object 0x{:x}sub{} not found in OD",
                            restore.index, restore.sub
                        );
                    }
                } else {
                    warn!("Saved object 0x{:x} not found in OD", restore.index);
                }
            }
            PersistNodeRef::Unknown(id) => warn!("Unknown persisted object read: {}", id[0]),
        }
    }
    write_pending_count(od, pending_count);
}

/// Returns true for the RPDO (0x1600) and TPDO (0x1A00) mapping parameter objects
fn is_pdo_mapping_index(index: u16) -> bool {
    matches!(index, 0x1600..=0x17FF | 0x1A00..=0x1BFF)
}

/// Write the stored count of a PDO mapping object, held back until its entries were restored
fn write_pending_count(od: &[ODEntry], pending: Option<(u16, &[u8])>) {
    let Some((index, count)) = pending else {
        return;
    };
    if let Some(obj) = find_object(od, index) {
        if let Err(abort_code) = obj.write(0, count) {
            warn!(
                "Error restoring object 0x{:x}sub0: {:x}",
                index, abort_code as u32
            );
        }
    }
}

/// Restore all stored objects in stored data to the object dict
pub fn restore_stored_objects(od: &[ODEntry], stored_data: &[u8]) {
    restore_stored_objects_ranged(od, stored_data, 0, u16::MAX);
}

/// Restore only communications objects from the stored data to the object dict
///
/// Communications objects are objects 0x1000-0x1fff.
pub fn restore_stored_comm_objects(od: &[ODEntry], stored_data: &[u8]) {
    restore_stored_objects_ranged(od, stored_data, 0x1000, 0x1fff);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object_dict::{
        ConstField, NullTermByteField, ProvidesSubObjects, ScalarFieldU16, ScalarFieldU32, SubInfo,
        SubObjectAccess,
    };
    use zencan_common::object_model::{DataType, ObjectCode};

    use crate::persist::serialize;

    #[test]
    fn test_serialize_deserialize() {
        #[derive(Default)]
        struct Object100 {
            value1: ScalarFieldU32,
            value2: ScalarFieldU16,
        }

        impl ProvidesSubObjects for Object100 {
            fn get_sub_object(&self, sub: u8) -> Option<(SubInfo, &dyn SubObjectAccess)> {
                match sub {
                    0 => Some((
                        SubInfo::MAX_SUB_NUMBER,
                        const { &ConstField::new(2u8.to_le_bytes()) },
                    )),
                    1 => Some((
                        SubInfo {
                            data_type: DataType::UInt32,
                            persist: true,
                            ..Default::default()
                        },
                        &self.value1,
                    )),
                    2 => Some((
                        SubInfo {
                            data_type: DataType::UInt32,
                            persist: false,
                            ..Default::default()
                        },
                        &self.value2,
                    )),
                    _ => None,
                }
            }

            fn object_code(&self) -> ObjectCode {
                ObjectCode::Record
            }
        }

        #[derive(Default)]
        struct Object200 {
            string: NullTermByteField<15>,
        }

        impl ProvidesSubObjects for Object200 {
            fn get_sub_object(&self, sub: u8) -> Option<(SubInfo, &dyn SubObjectAccess)> {
                match sub {
                    0 => Some((
                        SubInfo::new_visible_str(self.string.len()).persist(true),
                        &self.string,
                    )),
                    _ => None,
                }
            }

            fn object_code(&self) -> ObjectCode {
                ObjectCode::Var
            }
        }

        let inst100 = Box::leak(Box::new(Object100::default()));
        let inst200 = Box::leak(Box::new(Object200::default()));

        struct TestOd {
            entries: &'static [ODEntry<'static>],
        }

        let entries = Box::leak(Box::new([
            ODEntry {
                index: 0x100,
                object: inst100,
            },
            ODEntry {
                index: 0x200,
                object: inst200,
            },
        ]));
        let od = Box::leak(Box::new(TestOd { entries }));
        inst100.value1.store(42);
        inst200.string.set_str("test".as_bytes()).unwrap();

        let data = RefCell::new(Vec::new());
        serialize(od.entries, &mut |reader, _size| {
            const CHUNK_SIZE: usize = 2;
            let mut buf = [0; CHUNK_SIZE];
            loop {
                let n = reader.read(&mut buf).unwrap();
                data.borrow_mut().extend_from_slice(&buf[..n]);
                if n < buf.len() {
                    break;
                }
            }
        });

        let data = data.take();
        assert_eq!(20, data.len());
        assert_eq!(data.len(), serialized_size(od.entries));

        let mut deser = PersistNodeReader::new(&data);
        assert_eq!(
            deser.next().unwrap(),
            PersistNodeRef::ObjectValue(ObjectValue {
                index: 0x100,
                sub: 1,
                data: &42u32.to_le_bytes()
            })
        );
        assert_eq!(
            deser.next().unwrap(),
            PersistNodeRef::ObjectValue(ObjectValue {
                index: 0x200,
                sub: 0,
                data: "test".as_bytes()
            })
        );
        assert_eq!(deser.next(), None);
    }

    /// Values longer than the serialization chunk, and values as short as a boolean, are saved and
    /// restored
    #[test]
    fn test_save_and_restore_values_of_any_length() {
        use crate::object_dict::{ByteField, ScalarFieldBool};

        const LEN: usize = 100;

        struct Object {
            string: NullTermByteField<LEN>,
            bytes: ByteField<LEN>,
            boolean: ScalarFieldBool,
        }

        impl ProvidesSubObjects for Object {
            fn get_sub_object(&self, sub: u8) -> Option<(SubInfo, &dyn SubObjectAccess)> {
                let info = |data_type| {
                    SubInfo {
                        data_type,
                        ..Default::default()
                    }
                    .rw_access()
                    .persist(true)
                };
                match sub {
                    0 => Some((
                        SubInfo::MAX_SUB_NUMBER,
                        const { &ConstField::new(3u8.to_le_bytes()) },
                    )),
                    1 => Some((info(DataType::VisibleString(LEN)), &self.string)),
                    2 => Some((info(DataType::OctetString(LEN)), &self.bytes)),
                    3 => Some((info(DataType::Boolean), &self.boolean)),
                    _ => None,
                }
            }

            fn object_code(&self) -> ObjectCode {
                ObjectCode::Record
            }
        }

        let object: &'static Object = Box::leak(Box::new(Object {
            string: NullTermByteField::new([0; LEN]),
            bytes: ByteField::new([0; LEN]),
            boolean: ScalarFieldBool::new(false),
        }));
        let od = [ODEntry {
            index: 0x2000,
            object,
        }];
        let bytes: [u8; LEN] = core::array::from_fn(|i| i as u8 + 1);

        // Around the chunk size of 32, and its multiples
        for len in [0, 1, 31, 32, 33, 63, 64, 65, LEN] {
            object.string.set_str(&bytes[..len]).unwrap();
            object.bytes.store(bytes);
            object.boolean.store(true);
            let mut saved = Vec::new();
            serialize(&od, &mut |reader, size| {
                saved.resize(size, 0);
                reader.read_exact(&mut saved).unwrap();
                // Nothing is left over
                assert_eq!(0, reader.read(&mut [0]).unwrap());
            });

            object.string.set_str(b"other").unwrap();
            object.bytes.store([0; LEN]);
            object.boolean.store(false);
            restore_stored_objects(&od, &saved);
            let mut buf = [0; LEN];
            assert_eq!(Ok(len), od[0].object.read(1, 0, &mut buf));
            assert_eq!(bytes[..len], buf[..len]);
            assert_eq!(bytes, object.bytes.load());
            assert!(object.boolean.load());
        }
    }
}
