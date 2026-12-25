//! A storage backend that can lose unsynced writes, as a power failure does.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use redb::{BackendError, StorageBackend};

#[derive(Clone, Debug)]
enum Change {
    Write(u64, Vec<u8>),
    Resize(u64),
}

#[derive(Debug, Default)]
struct Disk {
    synced: Vec<u8>,
    visible: Vec<u8>,
    unsynced: Vec<Change>,
    operations_left: Option<u32>,
}

/// A disk that keeps synced data and may drop anything written since.
#[derive(Clone, Debug, Default)]
pub struct PowerLossDisk(Arc<Mutex<Disk>>);

impl PowerLossDisk {
    /// Makes every operation fail after `operations` more changes or syncs.
    pub fn fail_after(&self, operations: u32) { self.lock().operations_left = Some(operations); }

    /// Returns the disk as found after power returns.
    ///
    /// Each bit of `survivors` says whether one unsynced change reached the
    /// disk. Real disks can also keep a later write and lose an earlier one.
    pub fn after_power_loss(&self, survivors: u64) -> Self {
        let disk = self.lock();
        let mut image = disk.synced.clone();
        for (position, change) in disk.unsynced.iter().enumerate() {
            let bit = u32::try_from(position).unwrap_or(u32::MAX);
            if survivors.rotate_right(bit) & 1 == 1 {
                apply(&mut image, change);
            }
        }
        Self::holding(image)
    }

    fn holding(image: Vec<u8>) -> Self {
        Self(Arc::new(Mutex::new(Disk {
            synced: image.clone(),
            visible: image,
            ..Disk::default()
        })))
    }

    fn lock(&self) -> MutexGuard<'_, Disk> { self.0.lock().unwrap_or_else(PoisonError::into_inner) }

    fn change(&self, change: Change) -> Result<(), BackendError> {
        let mut disk = self.lock();
        disk.spend_operation()?;
        apply(&mut disk.visible, &change);
        disk.unsynced.push(change);
        Ok(())
    }
}

impl Disk {
    fn spend_operation(&mut self) -> Result<(), BackendError> {
        if let Some(left) = &mut self.operations_left {
            *left = left
                .checked_sub(1)
                .ok_or_else(|| BackendError::Io(std::io::ErrorKind::StorageFull.into()))?;
        }
        Ok(())
    }
}

fn apply(image: &mut Vec<u8>, change: &Change) {
    match change {
        Change::Resize(length) => image.resize(index(*length), 0),
        Change::Write(offset, data) => {
            let start = index(*offset);
            let end = start.saturating_add(data.len());
            // A surviving write can lie beyond a resize that was lost.
            if image.len() < end {
                image.resize(end, 0);
            }
            if let Some(target) = image.get_mut(start..end) {
                target.copy_from_slice(data);
            }
        }
    }
}

fn index(offset: u64) -> usize { usize::try_from(offset).unwrap_or(usize::MAX) }

impl StorageBackend for PowerLossDisk {
    fn len(&self) -> Result<u64, BackendError> { Ok(self.lock().visible.len() as u64) }

    fn read(&self, offset: u64, out: &mut [u8]) -> Result<(), BackendError> {
        let start = index(offset);
        let disk = self.lock();
        let source = disk
            .visible
            .get(start..start.saturating_add(out.len()))
            .ok_or_else(|| BackendError::Io(std::io::ErrorKind::UnexpectedEof.into()))?;
        out.copy_from_slice(source);
        Ok(())
    }

    fn set_len(&self, len: u64) -> Result<(), BackendError> { self.change(Change::Resize(len)) }

    fn write(&self, offset: u64, data: &[u8]) -> Result<(), BackendError> {
        self.change(Change::Write(offset, data.to_vec()))
    }

    fn sync_data(&self) -> Result<(), BackendError> {
        let mut disk = self.lock();
        disk.spend_operation()?;
        disk.synced = disk.visible.clone();
        disk.unsynced.clear();
        Ok(())
    }
}
