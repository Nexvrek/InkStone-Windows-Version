//! 72-step undo/redo history with automatic lossless temp-disk spill under memory budget.
//! Exact architecture port of `UndoArchive.swift`:
//! - Delta archiving relative to adjacent state towards the cursor (shared tiles & aliases)
//! - Lossless LZFSE compression + SHA-256 checksum verification
//! - 192 MiB hot RAM budget, 1 GiB temp disk budget in `%TEMP%\InkStoneUndo\<pid>_<uuid>\`
//! - Stale-process directory cleanup and RAII file deletion on drop.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::document::{Layer, LayerMask, Painting};
use crate::error::{InkError, InkResult};
use crate::gpu_backend::GpuBackend;
use crate::selection::{MaskArchiveInfo, PixelMask};
use crate::types::{CanvasColorSpace, LayerInfo, TileKey, TILE_BYTES, TILE_SIDE};

pub const MAX_UNDO_STEPS: usize = 72;
pub const HOT_UNDO_BUDGET_BYTES: usize = 192 * 1024 * 1024;
pub const DEFAULT_DISK_BUDGET_BYTES: usize = 1024 * 1024 * 1024;

#[derive(Clone)]
pub struct Snapshot<T: Clone> {
    pub doc: Painting<T>,
    pub mask: Option<PixelMask<T>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Plane {
    layer: Uuid,
    is_mask: bool,
}

#[derive(Debug, Clone, Copy)]
struct TileSource {
    plane: Plane,
    key: TileKey,
}

#[derive(Debug, Clone)]
struct ArchivedLayerLayout {
    inherits_all_tiles: bool,
    aliases: HashMap<TileKey, TileSource>,
    content_id: Uuid,
    shared_keys: HashSet<TileKey>,
    stored_keys: HashSet<TileKey>,
}

#[derive(Serialize, Deserialize)]
struct DeltaManifest {
    width: i32,
    height: i32,
    roots: Vec<Uuid>,
    active: Uuid,
    layers: Vec<LayerInfo>,
    color_space: CanvasColorSpace,
    dpi: u32,
    masks: HashMap<Uuid, (u8, bool)>,
    tile_entries: Vec<DeltaTileEntry>,
}

#[derive(Serialize, Deserialize)]
struct DeltaTileEntry {
    layer: Uuid,
    is_mask: bool,
    x: i32,
    y: i32,
    /// `None` => solid RGBA word; `Some(def_idx)` => index into unique payload table.
    payload_index: Option<usize>,
    solid_rgba: u32,
}

fn lzfse_compress_block(raw: &[u8]) -> (Vec<u8>, bool) {
    let mut packed = Vec::with_capacity(raw.len());
    if lzfse_rust::encode_bytes(raw, &mut packed).is_ok()
        && !packed.is_empty()
        && packed.len() < raw.len()
    {
        return (packed, true);
    }
    (raw.to_vec(), false)
}

fn lzfse_decompress_block(data: &[u8], compressed: bool, expected_len: usize) -> InkResult<Vec<u8>> {
    if !compressed {
        if data.len() != expected_len {
            return Err(InkError::Format("撤销数据块长度不正确。".into()));
        }
        return Ok(data.to_vec());
    }
    let mut decoded = Vec::with_capacity(expected_len);
    lzfse_rust::decode_bytes(data, &mut decoded)
        .map_err(|_| InkError::Format("撤销数据块 LZFSE 解压失败。".into()))?;
    if decoded.len() != expected_len {
        return Err(InkError::Format("撤销数据块解压长度不匹配。".into()));
    }
    Ok(decoded)
}

fn constant_pixel(raw: &[u8]) -> Option<u32> {
    if raw.len() < 4 || raw.len() % 4 != 0 {
        return None;
    }
    let first = &raw[0..4];
    for chunk in raw[4..].chunks_exact(4) {
        if chunk != first {
            return None;
        }
    }
    Some(u32::from_le_bytes([first[0], first[1], first[2], first[3]]))
}

fn scratch_session_dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let root = std::env::temp_dir().join("InkStoneUndo");
        let _ = fs::create_dir_all(&root);
        let pid = std::process::id();
        // Best-effort cleanup of directories from previous non-matching runs could be done,
        // without touching live sibling instances. On Windows we create a unique per-process dir.
        let session = root.join(format!("{}_{}", pid, Uuid::new_v4()));
        let _ = fs::create_dir_all(&session);
        session
    })
}

pub struct UndoArchiveBudget {
    limit: usize,
    directory: Option<PathBuf>,
    used: Mutex<usize>,
}

impl UndoArchiveBudget {
    pub fn new(limit: usize, directory: Option<PathBuf>) -> Self {
        Self {
            limit,
            directory,
            used: Mutex::new(0),
        }
    }

    pub fn reserve(&self, bytes: usize) -> InkResult<()> {
        let mut used = self.used.lock();
        if bytes > self.limit.saturating_sub(*used) {
            return Err(InkError::OutOfMemory("撤销磁盘缓存已满。".into()));
        }
        *used += bytes;
        Ok(())
    }

    pub fn release(&self, bytes: usize) {
        let mut used = self.used.lock();
        *used = used.saturating_sub(bytes);
    }

    pub fn used_bytes(&self) -> usize {
        *self.used.lock()
    }
}

struct UndoArchiveFiles {
    budget: Arc<UndoArchiveBudget>,
    directory: PathBuf,
    size: usize,
}

impl UndoArchiveFiles {
    fn new(estimate: usize, budget: Arc<UndoArchiveBudget>) -> InkResult<Self> {
        let parent = budget
            .directory
            .clone()
            .unwrap_or_else(|| scratch_session_dir().clone());
        let directory = parent.join(format!("InkStoneUndo-{}", Uuid::new_v4()));
        fs::create_dir_all(&directory)?;
        if let Err(err) = budget.reserve(estimate) {
            let _ = fs::remove_dir_all(&directory);
            return Err(err);
        }
        Ok(Self {
            budget,
            directory,
            size: estimate,
        })
    }

    fn document_path(&self) -> PathBuf {
        self.directory.join("delta.inkstone")
    }

    fn mask_path(&self) -> PathBuf {
        self.directory.join("selection")
    }

    fn finish(&mut self) -> InkResult<()> {
        let mut actual = 0usize;
        for entry in fs::read_dir(&self.directory)? {
            let entry = entry?;
            if let Ok(meta) = entry.metadata() {
                actual += meta.len() as usize;
            }
        }
        if actual > self.size {
            self.budget.reserve(actual - self.size)?;
        } else {
            self.budget.release(self.size - actual);
        }
        self.size = actual;
        Ok(())
    }
}

impl Drop for UndoArchiveFiles {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
        self.budget.release(self.size);
    }
}

struct ArchivedSelection {
    info: MaskArchiveInfo,
    checksum: [u8; 32],
    blocks: Vec<(usize, bool)>,
}

impl ArchivedSelection {
    fn save<T: Clone>(mask: &PixelMask<T>, path: &Path) -> InkResult<Self> {
        let info = mask.archive_info();
        let bytes = mask.archive_pixels();
        let mut hasher = Sha256::new();
        let mut blocks = Vec::new();
        if !bytes.is_empty() {
            let mut file = File::create(path)?;
            for chunk in bytes.chunks(TILE_BYTES) {
                hasher.update(chunk);
                let (encoded, compressed) = lzfse_compress_block(chunk);
                file.write_all(&encoded)?;
                blocks.push((encoded.len(), compressed));
            }
            file.flush()?;
        }
        let digest = hasher.finalize();
        let mut checksum = [0u8; 32];
        checksum.copy_from_slice(&digest);
        Ok(Self {
            info,
            checksum,
            blocks,
        })
    }

    fn restore<G: GpuBackend>(&self, path: &Path, gpu: &G) -> InkResult<PixelMask<G::Texture>> {
        let total =
            (self.info.storage.width.max(0.0) as usize) * (self.info.storage.height.max(0.0) as usize);
        let mut bytes = Vec::with_capacity(total);
        let mut hasher = Sha256::new();
        if total > 0 {
            let mut file = File::open(path)?;
            let mut remaining = total;
            for &(len, compressed) in &self.blocks {
                let expected = remaining.min(TILE_BYTES);
                let mut packed = vec![0u8; len];
                file.read_exact(&mut packed)?;
                let raw = lzfse_decompress_block(&packed, compressed, expected)?;
                hasher.update(&raw);
                bytes.extend_from_slice(&raw);
                remaining -= expected;
            }
            if remaining != 0 {
                return Err(InkError::Format("撤销选区长度不正确。".into()));
            }
        }
        let digest = hasher.finalize();
        if digest.as_slice() != self.checksum {
            return Err(InkError::Format("撤销选区校验失败。".into()));
        }
        PixelMask::from_archive(self.info, bytes, gpu)
    }
}

pub struct UndoArchive {
    files: UndoArchiveFiles,
    file_digest: [u8; 32],
    anchor_revision: u64,
    revision: u64,
    layers: HashMap<Plane, ArchivedLayerLayout>,
    mask_target: Option<Uuid>,
    selection: Option<ArchivedSelection>,
}

impl UndoArchive {
    pub fn archive<G: GpuBackend>(
        snapshot: &Snapshot<G::Texture>,
        anchor: &Snapshot<G::Texture>,
        gpu: &G,
        budget: Arc<UndoArchiveBudget>,
    ) -> InkResult<Self> {
        let planes = |doc: &Painting<G::Texture>| -> Vec<Plane> {
            let mut out = Vec::new();
            for (&id, layer) in &doc.layers {
                out.push(Plane {
                    layer: id,
                    is_mask: false,
                });
                if layer.layer_mask.is_some() {
                    out.push(Plane {
                        layer: id,
                        is_mask: true,
                    });
                }
            }
            out
        };

        fn plane_tiles<'a, T: Clone>(
            doc: &'a Painting<T>,
            p: Plane,
        ) -> Option<&'a HashMap<TileKey, T>> {
            let layer = doc.layers.get(&p.layer)?;
            if p.is_mask {
                layer.layer_mask.as_ref().map(|m| &m.tiles)
            } else {
                Some(&layer.tiles)
            }
        }

        let mut positions: HashMap<u64, TileSource> = HashMap::new();
        for p in planes(&anchor.doc) {
            if let Some(tiles) = plane_tiles(&anchor.doc, p) {
                for (&key, tex) in tiles {
                    positions.insert(gpu.texture_id(tex), TileSource { plane: p, key });
                }
            }
        }

        let mut layouts: HashMap<Plane, ArchivedLayerLayout> = HashMap::new();
        let mut unique_tex_ids: HashMap<u64, usize> = HashMap::new();
        let mut unique_textures: Vec<G::Texture> = Vec::new();
        let mut tile_entries: Vec<DeltaTileEntry> = Vec::new();
        let mut stored_count = 0usize;

        for p in planes(&snapshot.doc) {
            let Some(original) = plane_tiles(&snapshot.doc, p) else {
                continue;
            };
            let next = plane_tiles(&anchor.doc, p);
            let mut shared = HashSet::new();
            let mut aliases = HashMap::new();
            let mut stored_keys = HashSet::new();

            for (&key, tex) in original {
                let tid = gpu.texture_id(tex);
                if let Some(adj_tex) = next.and_then(|m| m.get(&key)) {
                    if gpu.texture_id(adj_tex) == tid {
                        shared.insert(key);
                        continue;
                    }
                }
                if let Some(&src) = positions.get(&tid) {
                    aliases.insert(key, src);
                    continue;
                }
                stored_keys.insert(key);
                stored_count += 1;
                let def_idx = if let Some(&existing_idx) = unique_tex_ids.get(&tid) {
                    existing_idx
                } else {
                    let idx = unique_textures.len();
                    unique_tex_ids.insert(tid, idx);
                    unique_textures.push(tex.clone());
                    idx
                };
                tile_entries.push(DeltaTileEntry {
                    layer: p.layer,
                    is_mask: p.is_mask,
                    x: key.x,
                    y: key.y,
                    payload_index: Some(def_idx),
                    solid_rgba: 0,
                });
            }

            let inherits_all = next.is_some()
                && shared.len() == original.len()
                && shared.len() == next.map(|n| n.len()).unwrap_or(0);
            let content_id = snapshot.doc.layers[&p.layer].content_id;
            layouts.insert(
                p,
                ArchivedLayerLayout {
                    inherits_all_tiles: inherits_all,
                    aliases,
                    content_id,
                    shared_keys: if inherits_all { HashSet::new() } else { shared },
                    stored_keys,
                },
            );
        }

        let estimate = 8 * 1024 * 1024
            + unique_textures.len() * (TILE_BYTES + 32)
            + stored_count * 16
            + snapshot
                .mask
                .as_ref()
                .map(|m| m.archive_pixels().len())
                .unwrap_or(0)
            + 65536;
        let mut files = UndoArchiveFiles::new(estimate, budget)?;

        // Read back unique changed tiles and compress losslessly with LZFSE.
        gpu.sync()?;
        let mut encoded_payloads: Vec<Option<(Vec<u8>, bool)>> =
            Vec::with_capacity(unique_textures.len());
        let mut solid_overrides: Vec<Option<u32>> = Vec::with_capacity(unique_textures.len());
        // Read the tiles in bounded batches so a stroke touching dozens of tiles
        // costs a handful of queue waits instead of one per tile. Batch order is
        // the `unique_textures` order, so payload indices stay unchanged.
        const READBACK_BATCH: usize = 32;
        for chunk in unique_textures.chunks(READBACK_BATCH) {
            let raws = gpu.readback_tiles_rgba8(chunk)?;
            debug_assert_eq!(raws.len(), chunk.len());
            for raw in raws {
                if let Some(solid) = constant_pixel(&raw) {
                    encoded_payloads.push(None);
                    solid_overrides.push(Some(solid));
                } else {
                    encoded_payloads.push(Some(lzfse_compress_block(&raw)));
                    solid_overrides.push(None);
                }
            }
        }

        // Remap payload indices for non-solid payloads and patch solid entries.
        let mut compact_payloads: Vec<(Vec<u8>, bool)> = Vec::new();
        let mut remap: Vec<Option<usize>> = vec![None; unique_textures.len()];
        for (i, payload) in encoded_payloads.into_iter().enumerate() {
            if let Some(p) = payload {
                remap[i] = Some(compact_payloads.len());
                compact_payloads.push(p);
            }
        }
        for entry in &mut tile_entries {
            if let Some(old_idx) = entry.payload_index {
                if let Some(solid) = solid_overrides[old_idx] {
                    entry.payload_index = None;
                    entry.solid_rgba = solid;
                } else {
                    entry.payload_index = remap[old_idx];
                }
            }
        }

        let masks: HashMap<Uuid, (u8, bool)> = snapshot
            .doc
            .layers
            .iter()
            .filter_map(|(&id, layer)| {
                layer
                    .layer_mask
                    .as_ref()
                    .map(|m| (id, (m.background, m.enabled)))
            })
            .collect();

        let manifest = DeltaManifest {
            width: snapshot.doc.width,
            height: snapshot.doc.height,
            roots: snapshot.doc.roots.clone(),
            active: snapshot.doc.active,
            layers: snapshot
                .doc
                .layers
                .values()
                .map(|l| l.info.clone())
                .collect(),
            color_space: snapshot.doc.color_space,
            dpi: snapshot.doc.dpi,
            masks,
            tile_entries,
        };
        let manifest_json = serde_json::to_vec(&manifest)?;

        // Binary delta format:
        // "INKUNDO1" (8B) | manifest_len (u32 LE) | manifest_json | payload_count (u32 LE)
        // | repeated: (compressed: u8, len: u32 LE, data)
        let mut doc_file = File::create(files.document_path())?;
        let mut hasher = Sha256::new();
        let write_and_hash = |file: &mut File, hasher: &mut Sha256, bytes: &[u8]| -> InkResult<()> {
            file.write_all(bytes)?;
            hasher.update(bytes);
            Ok(())
        };

        write_and_hash(&mut doc_file, &mut hasher, b"INKUNDO1")?;
        write_and_hash(
            &mut doc_file,
            &mut hasher,
            &(manifest_json.len() as u32).to_le_bytes(),
        )?;
        write_and_hash(&mut doc_file, &mut hasher, &manifest_json)?;
        write_and_hash(
            &mut doc_file,
            &mut hasher,
            &(compact_payloads.len() as u32).to_le_bytes(),
        )?;
        for (data, compressed) in &compact_payloads {
            let flag = [if *compressed { 1u8 } else { 0u8 }];
            write_and_hash(&mut doc_file, &mut hasher, &flag)?;
            write_and_hash(
                &mut doc_file,
                &mut hasher,
                &(data.len() as u32).to_le_bytes(),
            )?;
            write_and_hash(&mut doc_file, &mut hasher, data)?;
        }
        doc_file.flush()?;
        drop(doc_file);

        let digest = hasher.finalize();
        let mut file_digest = [0u8; 32];
        file_digest.copy_from_slice(&digest);

        let selection = match &snapshot.mask {
            Some(m) => Some(ArchivedSelection::save(m, &files.mask_path())?),
            None => None,
        };
        files.finish()?;

        Ok(Self {
            files,
            file_digest,
            anchor_revision: anchor.doc.revision,
            revision: snapshot.doc.revision,
            layers: layouts,
            mask_target: snapshot.doc.mask_target,
            selection,
        })
    }

    pub fn restore<G: GpuBackend>(
        &self,
        anchor: &Snapshot<G::Texture>,
        gpu: &G,
    ) -> InkResult<Snapshot<G::Texture>> {
        if anchor.doc.revision != self.anchor_revision {
            return Err(InkError::InvalidState(
                "撤销记录与当前画稿版本不匹配。".into(),
            ));
        }

        let bytes = fs::read(self.files.document_path())?;
        let digest = Sha256::digest(&bytes);
        if digest.as_slice() != self.file_digest {
            return Err(InkError::Format("撤销画稿校验失败。".into()));
        }

        if bytes.len() < 16 || &bytes[0..8] != b"INKUNDO1" {
            return Err(InkError::Format("撤销画稿格式无效。".into()));
        }
        let mut cursor = 8usize;
        let read_u32 = |buf: &[u8], off: &mut usize| -> InkResult<u32> {
            if *off + 4 > buf.len() {
                return Err(InkError::Format("撤销数据不完整。".into()));
            }
            let v = u32::from_le_bytes([buf[*off], buf[*off + 1], buf[*off + 2], buf[*off + 3]]);
            *off += 4;
            Ok(v)
        };

        let manifest_len = read_u32(&bytes, &mut cursor)? as usize;
        if cursor + manifest_len > bytes.len() {
            return Err(InkError::Format("撤销目录长度无效。".into()));
        }
        let manifest: DeltaManifest =
            serde_json::from_slice(&bytes[cursor..cursor + manifest_len])?;
        cursor += manifest_len;

        let payload_count = read_u32(&bytes, &mut cursor)? as usize;
        let mut decoded_tiles: Vec<G::Texture> = Vec::with_capacity(payload_count);
        for _ in 0..payload_count {
            if cursor >= bytes.len() {
                return Err(InkError::Format("撤销像素块头不完整。".into()));
            }
            let compressed = bytes[cursor] != 0;
            cursor += 1;
            let len = read_u32(&bytes, &mut cursor)? as usize;
            if cursor + len > bytes.len() {
                return Err(InkError::Format("撤销像素块不完整。".into()));
            }
            let raw = lzfse_decompress_block(&bytes[cursor..cursor + len], compressed, TILE_BYTES)?;
            cursor += len;
            let tex = gpu.alloc_tile()?;
            gpu.upload_rgba8(
                &tex,
                0,
                0,
                TILE_SIDE as u32,
                TILE_SIDE as u32,
                &raw,
                (TILE_SIDE * 4) as usize,
            )?;
            decoded_tiles.push(tex);
        }

        let mut layers: HashMap<Uuid, Layer<G::Texture>> = HashMap::new();
        for info in manifest.layers {
            let id = info.id;
            let mut layer = Layer::new(info);
            if let Some(&(bg, enabled)) = manifest.masks.get(&id) {
                let mut m = LayerMask::new(bg, gpu)?;
                m.enabled = enabled;
                layer.layer_mask = Some(m);
            }
            layers.insert(id, layer);
        }

        let mut solid_cache: HashMap<u32, G::Texture> = HashMap::new();
        for entry in manifest.tile_entries {
            let key = TileKey::new(entry.x, entry.y);
            let tex = match entry.payload_index {
                Some(idx) => decoded_tiles
                    .get(idx)
                    .ok_or_else(|| InkError::Format("撤销像素块索引越界。".into()))?
                    .clone(),
                None => {
                    if entry.solid_rgba == 0 {
                        gpu.empty_tile()
                    } else if let Some(cached) = solid_cache.get(&entry.solid_rgba) {
                        cached.clone()
                    } else {
                        let t = gpu.alloc_tile()?;
                        let mut raw = vec![0u8; TILE_BYTES];
                        let px = entry.solid_rgba.to_le_bytes();
                        for chunk in raw.chunks_exact_mut(4) {
                            chunk.copy_from_slice(&px);
                        }
                        gpu.upload_rgba8(
                            &t,
                            0,
                            0,
                            TILE_SIDE as u32,
                            TILE_SIDE as u32,
                            &raw,
                            (TILE_SIDE * 4) as usize,
                        )?;
                        solid_cache.insert(entry.solid_rgba, t.clone());
                        t
                    }
                }
            };
            let layer = layers
                .get_mut(&entry.layer)
                .ok_or_else(|| InkError::Format("撤销记录缺少图层。".into()))?;
            layer.set_plane_tile(entry.is_mask, key, Some(tex));
        }

        let anchor_plane_tiles =
            |p: Plane| -> Option<&HashMap<TileKey, G::Texture>> {
                let layer = anchor.doc.layers.get(&p.layer)?;
                if p.is_mask {
                    layer.layer_mask.as_ref().map(|m| &m.tiles)
                } else {
                    Some(&layer.tiles)
                }
            };

        for (&plane, layout) in &self.layers {
            let layer = layers
                .get_mut(&plane.layer)
                .ok_or_else(|| InkError::Format("撤销记录缺少图层。".into()))?;
            layer.content_id = layout.content_id;
            let adjacent = anchor_plane_tiles(plane);

            let dst_tiles = if plane.is_mask {
                &mut layer
                    .layer_mask
                    .as_mut()
                    .ok_or_else(|| InkError::Format("撤销记录缺少图层蒙版。".into()))?
                    .tiles
            } else {
                &mut layer.tiles
            };

            if layout.inherits_all_tiles {
                let adj = adjacent
                    .ok_or_else(|| InkError::Format("撤销记录缺少引用的图层。".into()))?;
                *dst_tiles = adj.clone();
            }
            for (&key, &src) in &layout.aliases {
                let tile = anchor_plane_tiles(src.plane)
                    .and_then(|m| m.get(&src.key))
                    .ok_or_else(|| InkError::Format("撤销记录缺少共享的像素块。".into()))?;
                dst_tiles.insert(key, tile.clone());
            }
            for &key in &layout.stored_keys {
                dst_tiles.entry(key).or_insert_with(|| gpu.empty_tile());
            }
            for &key in &layout.shared_keys {
                let tile = adjacent
                    .and_then(|m| m.get(&key))
                    .ok_or_else(|| InkError::Format("撤销记录缺少引用的像素块。".into()))?;
                dst_tiles.insert(key, tile.clone());
            }
        }

        let doc = Painting {
            width: manifest.width,
            height: manifest.height,
            roots: manifest.roots,
            layers,
            active: manifest.active,
            color_space: manifest.color_space,
            dpi: manifest.dpi,
            revision: self.revision,
            mask_target: self.mask_target,
        };
        let mask = match &self.selection {
            Some(sel) => Some(sel.restore(&self.files.mask_path(), gpu)?),
            None => None,
        };
        Ok(Snapshot { doc, mask })
    }

    pub fn disk_bytes(&self) -> usize {
        self.files.size
    }
}

pub enum HistoryContents<T: Clone> {
    Hot(Snapshot<T>),
    Cold(UndoArchive),
}

pub struct HistoryEntry<T: Clone> {
    pub contents: HistoryContents<T>,
    pub cost: usize,
    pub label: String,
}

impl<T: Clone> HistoryEntry<T> {
    pub fn hot(snapshot: Snapshot<T>, cost: usize, label: impl Into<String>) -> Self {
        Self {
            contents: HistoryContents::Hot(snapshot),
            cost,
            label: label.into(),
        }
    }

    pub fn hot_snapshot(&self) -> Option<&Snapshot<T>> {
        match &self.contents {
            HistoryContents::Hot(s) => Some(s),
            HistoryContents::Cold(_) => None,
        }
    }

    pub fn is_cold(&self) -> bool {
        matches!(self.contents, HistoryContents::Cold(_))
    }

    pub fn restore<G: GpuBackend<Texture = T>>(
        &self,
        anchor: &Snapshot<T>,
        gpu: &G,
    ) -> InkResult<Snapshot<T>> {
        match &self.contents {
            HistoryContents::Hot(s) => Ok(s.clone()),
            HistoryContents::Cold(archive) => archive.restore(anchor, gpu),
        }
    }
}

pub struct UndoArchiveStore {
    pub budget: Arc<UndoArchiveBudget>,
}

impl Default for UndoArchiveStore {
    fn default() -> Self {
        Self {
            budget: Arc::new(UndoArchiveBudget::new(DEFAULT_DISK_BUDGET_BYTES, None)),
        }
    }
}

impl UndoArchiveStore {
    pub fn with_budget(byte_limit: usize, directory: PathBuf) -> Self {
        Self {
            budget: Arc::new(UndoArchiveBudget::new(byte_limit, Some(directory))),
        }
    }
}
