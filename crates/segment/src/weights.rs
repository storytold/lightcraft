//! Safetensors weights read on demand.
//!
//! Tensors are read from the file when a module asks for them (positional reads, no memory
//! map: `unsafe` stays in `lightcraft-sysmem`), so building only the point-prompt model never
//! touches the text encoder's bytes.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex};

use candle_core::{DType, Device, Shape, Tensor};
use candle_nn::var_builder::SimpleBackend;

use crate::{Error, Result};

struct Entry {
    /// `Err`: the header's name for a dtype LightCraft doesn't read (Meta's original checkpoint
    /// stores its RoPE tables as C64); the tensor is listed, and reading it fails
    dtype: std::result::Result<DType, String>,
    shape: Vec<usize>,
    start: u64,
    end: u64,
}

/// What the names of the text detector's tensors start with (the vision backbone is among them).
const DETECTOR_PREFIX: &str = "detector_model.";

/// A tensor every detector has, as a checkpoint of the detector alone names it.
const BARE_DETECTOR: &str = "vision_encoder.backbone.embeddings.patch_embeddings.projection.weight";

/// An open safetensors file: its header, and the file to read tensor bytes from.
pub struct Weights {
    file: Mutex<File>,
    entries: HashMap<String, Entry>,
    data_start: u64,
}

impl Weights {
    pub fn open(path: &Path) -> Result<Arc<Self>> {
        let mut file = File::open(path).map_err(|e| Error::Model(format!("{}: {e}", path.display())))?;
        let file_len = file.metadata().map_err(|e| Error::Model(format!("{}: {e}", path.display())))?.len();
        let mut len = [0u8; 8];
        file.read_exact(&mut len).map_err(|e| Error::Model(format!("{}: {e}", path.display())))?;
        let n = u64::from_le_bytes(len);
        if n > 100 << 20 || n.saturating_add(8) > file_len {
            return Err(Error::Model(format!("{}: not a safetensors file (header of {n} bytes)", path.display())));
        }
        let mut header = vec![0u8; n as usize];
        file.read_exact(&mut header).map_err(|e| Error::Model(format!("{}: {e}", path.display())))?;
        let header: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&header).map_err(|e| Error::Model(format!("{}: bad header: {e}", path.display())))?;
        let mut entries = HashMap::new();
        for (name, v) in header {
            if name == "__metadata__" {
                continue;
            }
            let dtype = match v.get("dtype").and_then(|d| d.as_str()) {
                Some("F32") => Ok(DType::F32),
                Some("BF16") => Ok(DType::BF16),
                other => Err(format!("{other:?}")),
            };
            let shape: Vec<usize> = v
                .get("shape")
                .and_then(|s| s.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_u64().map(|x| x as usize)).collect())
                .unwrap_or_default();
            let offsets: Vec<u64> =
                v.get("data_offsets").and_then(|s| s.as_array()).map(|a| a.iter().filter_map(|x| x.as_u64()).collect()).unwrap_or_default();
            let [start, end] = offsets[..] else { return Err(Error::Model(format!("{name}: bad data_offsets"))) };
            // an unreadable tensor's size isn't checked: its bytes are never read
            if let Ok(dtype) = dtype {
                let want = shape.iter().try_fold(dtype.size_in_bytes(), |a, d| a.checked_mul(*d));
                if end.checked_sub(start) != want.map(|w| w as u64) {
                    return Err(Error::Model(format!("{name}: size does not match its shape")));
                }
            }
            // the bytes must be in the file (a damaged or truncated download fails here, not later)
            if (8 + n).checked_add(end).is_none_or(|e| e > file_len) {
                return Err(Error::Model(format!("{}: tensor {name} lies outside the file (incomplete or damaged download?)", path.display())));
            }
            entries.insert(name, Entry { dtype, shape, start, end });
        }
        // a detector saved on its own (transformers' `Sam3Model`, as `unsloth/sam3.1`) leaves out the prefix that
        // the whole model's checkpoint gives its tensors
        if entries.contains_key(BARE_DETECTOR) && !entries.keys().any(|k| k.starts_with(DETECTOR_PREFIX)) {
            entries = entries.into_iter().map(|(name, e)| (format!("{DETECTOR_PREFIX}{name}"), e)).collect();
        }
        Ok(Arc::new(Self { file: Mutex::new(file), entries, data_start: 8 + n }))
    }

    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    /// Whether any tensor's name starts with `prefix`.
    pub fn has_prefix(&self, prefix: &str) -> bool {
        self.entries.keys().any(|k| k.starts_with(prefix))
    }

    /// Whether tensor `name` is there in a dtype [`Weights::read`] takes.
    pub fn readable(&self, name: &str) -> bool {
        self.entries.get(name).is_some_and(|e| e.dtype.is_ok())
    }

    /// The shape stored in the header for `name`, without reading its data.
    pub fn shape(&self, name: &str) -> Option<&[usize]> {
        self.entries.get(name).map(|e| e.shape.as_slice())
    }

    /// Tensor `name` as f32, on the CPU.
    pub fn read(&self, name: &str) -> Result<Tensor> {
        let e = self.entries.get(name).ok_or_else(|| Error::Model(format!("missing tensor `{name}`")))?;
        let dtype = match &e.dtype {
            Ok(dtype) => *dtype,
            Err(dtype) => return Err(Error::Model(format!("{name}: unsupported dtype {dtype} (LightCraft reads F32 and BF16)"))),
        };
        // checked against the file's length in `open`
        let len = usize::try_from(e.end.saturating_sub(e.start)).map_err(|_| Error::Model(format!("{name}: too large")))?;
        let mut bytes = vec![0u8; len];
        {
            let mut f = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            f.seek(SeekFrom::Start(self.data_start + e.start)).map_err(|err| Error::Model(format!("{name}: {err}")))?;
            f.read_exact(&mut bytes).map_err(|err| Error::Model(format!("{name}: {err}")))?;
        }
        let v: Vec<f32> = match dtype {
            // a bf16 is the upper half of the f32 with the same value
            DType::BF16 => bytes.as_chunks::<2>().0.iter().map(|c| f32::from_bits(u32::from(u16::from_le_bytes(*c)) << 16)).collect(),
            _ => bytes.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect(),
        };
        Ok(Tensor::from_vec(v, e.shape.as_slice(), &Device::Cpu)?)
    }
}

/// [`Weights`] as a candle `VarBuilder` backend.
pub struct Backend(pub Arc<Weights>);

impl SimpleBackend for Backend {
    fn get(&self, s: Shape, name: &str, _h: candle_nn::Init, dtype: DType, dev: &Device) -> candle_core::Result<Tensor> {
        // compare against the header first, so a wrong-shaped tensor is never read or copied to the device
        if let Some(stored) = self.0.shape(name)
            && stored != s.dims()
        {
            candle_core::bail!("shape mismatch for {name}: expected {s:?}, got {stored:?}")
        }
        self.get_unchecked(name, dtype, dev)
    }

    fn get_unchecked(&self, name: &str, dtype: DType, dev: &Device) -> candle_core::Result<Tensor> {
        let t = self.0.read(name).map_err(|e| candle_core::Error::Msg(e.to_string()))?;
        t.to_dtype(dtype)?.to_device(dev)
    }

    fn contains_tensor(&self, name: &str) -> bool {
        self.0.contains(name)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn write(name: &str, header: &str, data_len: usize) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("lc-weights-{name}-{}.safetensors", std::process::id()));
        let mut b = (header.len() as u64).to_le_bytes().to_vec();
        b.extend_from_slice(header.as_bytes());
        b.extend(std::iter::repeat_n(0u8, data_len));
        std::fs::write(&p, b).unwrap();
        p
    }

    #[test]
    fn wrong_expected_shape_fails_before_the_data_is_read() {
        let p = write("shape", r#"{"a":{"dtype":"F32","shape":[2,2],"data_offsets":[0,16]}}"#, 16);
        let backend = Backend(Weights::open(&p).unwrap());
        let ok = backend.get(Shape::from((2, 2)), "a", candle_nn::Init::Const(0.0), DType::F32, &Device::Cpu).unwrap();
        assert_eq!(ok.dims(), &[2, 2]);
        // cut the data off after opening: a read would now fail with an I/O error instead of a shape error
        std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_len(8).unwrap();
        let err = backend.get(Shape::from((3, 3)), "a", candle_nn::Init::Const(0.0), DType::F32, &Device::Cpu).unwrap_err().to_string();
        assert!(err.contains("shape mismatch"), "{err}");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn a_tensor_of_another_dtype_fails_when_read_not_when_opened() {
        // Meta's original checkpoint stores RoPE tables as C64 next to its F32 weights (#3378)
        let p = write(
            "c64",
            r#"{"freqs_cis":{"dtype":"C64","shape":[2],"data_offsets":[0,16]},"a":{"dtype":"F32","shape":[2],"data_offsets":[16,24]}}"#,
            24,
        );
        let w = Weights::open(&p).unwrap();
        assert!(w.contains("freqs_cis"));
        let err = w.read("freqs_cis").unwrap_err().to_string();
        assert!(err.contains("unsupported dtype") && err.contains("C64"), "{err}");
        assert_eq!(w.read("a").unwrap().dims(), &[2]);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn bf16_tensors_read_as_the_same_values() {
        let p = write("bf16", r#"{"a":{"dtype":"BF16","shape":[3],"data_offsets":[0,6]}}"#, 0);
        let mut b = std::fs::read(&p).unwrap();
        // 1.0, -2.0 and 0.15625
        b.extend([0x3f80u16, 0xc000, 0x3e20].iter().flat_map(|v| v.to_le_bytes()));
        std::fs::write(&p, b).unwrap();
        let t = Weights::open(&p).unwrap().read("a").unwrap();
        assert_eq!(t.to_vec1::<f32>().unwrap(), [1.0, -2.0, 0.15625]);
        // two bytes a value: a header that counts four is refused
        let wrong = write("bf16-size", r#"{"a":{"dtype":"BF16","shape":[3],"data_offsets":[0,12]}}"#, 12);
        assert!(Weights::open(&wrong).is_err());
        for f in [p, wrong] {
            let _ = std::fs::remove_file(f);
        }
    }

    #[test]
    fn a_detector_saved_on_its_own_is_found_under_the_whole_models_names() {
        let entry = r#"{"dtype":"F32","shape":[1],"data_offsets":[0,4]}"#;
        let bare = write("bare", &format!(r#"{{"{BARE_DETECTOR}":{entry},"text_projection.bias":{entry}}}"#), 4);
        let w = Weights::open(&bare).unwrap();
        assert!(w.contains(&format!("{DETECTOR_PREFIX}{BARE_DETECTOR}")) && w.contains("detector_model.text_projection.bias"));
        // the whole model's names stay as they are
        let whole = write("whole", &format!(r#"{{"{DETECTOR_PREFIX}{BARE_DETECTOR}":{entry},"tracker_model.a":{entry}}}"#), 4);
        assert!(Weights::open(&whole).unwrap().contains("tracker_model.a"));
        for f in [bare, whole] {
            let _ = std::fs::remove_file(f);
        }
    }

    #[test]
    fn tensors_must_lie_inside_the_file() {
        let ok = write("ok", r#"{"a":{"dtype":"F32","shape":[2,2],"data_offsets":[0,16]}}"#, 16);
        let w = Weights::open(&ok).unwrap();
        assert_eq!(w.read("a").unwrap().dims(), &[2, 2]);
        // a truncated download: the header promises bytes that aren't there
        let short = write("short", r#"{"a":{"dtype":"F32","shape":[2,2],"data_offsets":[0,16]}}"#, 8);
        assert!(Weights::open(&short).err().unwrap().to_string().contains("outside the file"));
        // hostile offsets: huge, or beyond u64
        let huge = write("huge", r#"{"a":{"dtype":"F32","shape":[1073741824,1073741824],"data_offsets":[0,4611686018427387904]}}"#, 16);
        assert!(Weights::open(&huge).is_err());
        let wrap = write("wrap", r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[18446744073709551612,18446744073709551616]}}"#, 16);
        assert!(Weights::open(&wrap).is_err());
        // a header longer than the file
        let p = std::env::temp_dir().join(format!("lc-weights-hdr-{}.safetensors", std::process::id()));
        std::fs::write(&p, 1000u64.to_le_bytes()).unwrap();
        assert!(Weights::open(&p).is_err());
        for f in [ok, short, huge, wrap, p] {
            let _ = std::fs::remove_file(f);
        }
    }
}
