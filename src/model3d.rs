//! Makes 3D models to print from a text prompt, with Tripo through fal's queue. fal answers with a
//! GLB, which slicers don't take and which has no real size, so it is turned into an STL here:
//! in millimeters, upright, standing on the plate.

use std::time::{Duration, Instant};

use nanocode_http::Client;
use serde_json::{Value, json};

use crate::{
    llm::Usage,
    spend::{Call, Cost, FAL, Failed, Kind, Spend, exchange},
};

const QUEUE: &str = "https://queue.fal.run/";
const MODEL: &str = "tripo3d/h3.1/text-to-3d";
/// fal's list price without textures; its answers don't say what they charged.
const USD: f64 = 0.10;
/// Finer than a printer's nozzle shows, and an STL of 7.5 MB, well under what Discord takes.
const FACES: usize = 150_000;
const CALL: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_secs(4);
const LIMIT: Duration = Duration::from_secs(6 * 60);
/// More than FACES asks for. It also bounds the work a malformed file can cause.
const MAX_TRIANGLES: usize = 350_000;
const MAX_NODES: usize = 10_000;

pub struct Models {
    client: Client,
    key: String,
}

/// Where a made model and a picture of it can be downloaded.
pub struct Made {
    pub mesh: String,
    pub preview: Option<String>,
    pub usd: f64,
}

impl Models {
    pub fn new(key: String) -> Result<Self, String> {
        Ok(Self { client: Client::builder().build().map_err(|error| error.to_string())?, key })
    }

    async fn call(&self, request: nanocode_http::RequestBuilder) -> Result<Value, Failed> {
        let (status, text) = exchange(request.header("authorization", format!("Key {}", self.key)), CALL).await?;
        if !(200..300).contains(&status) {
            return Err(Failed::unpaid(format!("HTTP {status}: {}", text.chars().take(300).collect::<String>())));
        }
        serde_json::from_str(&text).map_err(Failed::unsure)
    }

    pub async fn generate(&self, prompt: &str, spend: &Spend) -> Result<Made, String> {
        let made = self.run(prompt).await;
        let cost = match &made {
            Ok(_) => Cost::Listed(USD),
            Err(failed) if failed.unsure => Cost::Unknown,
            Err(failed) => return Err(failed.message.clone()),
        };
        spend.record(Call { id: None, kind: Kind::Model3d, provider: FAL, model: MODEL, usage: Usage::default(), cost }).await;
        made.map_err(|failed| failed.message)
    }

    async fn run(&self, prompt: &str) -> Result<Made, Failed> {
        let body = json!({ "prompt": prompt, "texture": false, "pbr": false, "face_limit": FACES });
        let queued = self.call(self.client.post(format!("{QUEUE}{MODEL}")).json(&body)).await?;
        let (status, response) = (queue_url(&queued, "status_url")?, queue_url(&queued, "response_url")?);
        let started = Instant::now();
        loop {
            nanocode_executor::sleep(POLL).await;
            // A status call that fails is asked again: the model is being made, and paid for, either way.
            if let Ok(state) = self.call(self.client.get(status)).await
                && state["status"] == "COMPLETED"
            {
                if let Some(error) = state["error"].as_str() {
                    return Err(Failed::unpaid(error));
                }
                break;
            }
            if started.elapsed() > LIMIT {
                return Err(Failed::unsure(format!("it wasn't done after {} minutes", LIMIT.as_secs() / 60)));
            }
        }
        let result = self.call(self.client.get(response)).await?;
        let mesh = result["model_mesh"]["url"].as_str().ok_or_else(|| Failed::unsure("fal answered without a model"))?;
        Ok(Made { mesh: mesh.to_owned(), preview: result["rendered_image"]["url"].as_str().map(str::to_owned), usd: USD })
    }
}

/// A link fal's queue gave, only when it is on the queue: the key goes with it.
fn queue_url<'a>(queued: &'a Value, field: &str) -> Result<&'a str, Failed> {
    queued[field].as_str().filter(|url| url.starts_with(QUEUE)).ok_or_else(|| Failed::unsure(format!("fal answered without a {field}")))
}

type Point = [f32; 3];
/// Columns first, as glTF writes them.
type Matrix = [f32; 16];

const IDENTITY: Matrix = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

pub struct Stl {
    pub bytes: Vec<u8>,
    /// Width, depth and height in millimeters.
    pub size: Point,
}

/// A GLB as a binary STL, height millimeters tall, centered and standing on the plate.
pub fn stl(glb: &[u8], height: f32) -> Result<Stl, String> {
    let mut triangles = triangles(glb)?;
    let (mut low, mut high) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for point in triangles.iter_mut().flatten() {
        // glTF's up is Y; a printer's is Z.
        *point = [point[0], -point[2], point[1]];
        for axis in 0..3 {
            low[axis] = low[axis].min(point[axis]);
            high[axis] = high[axis].max(point[axis]);
        }
    }
    let scale = height / (high[2] - low[2]);
    if !scale.is_finite() || scale <= 0.0 {
        return Err("The model is empty or flat".into());
    }
    let origin = [f32::midpoint(low[0], high[0]), f32::midpoint(low[1], high[1]), low[2]];
    let mut bytes = vec![0; 80];
    bytes.reserve(4 + triangles.len() * 50);
    bytes.extend((triangles.len() as u32).to_le_bytes());
    for triangle in &triangles {
        let [a, b, c] = triangle.map(|point| [0, 1, 2].map(|axis| (point[axis] - origin[axis]) * scale));
        for value in [normal(a, b, c), a, b, c].into_iter().flatten() {
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend([0, 0]);
    }
    Ok(Stl { bytes, size: [0, 1, 2].map(|axis| (high[axis] - low[axis]) * scale) })
}

fn normal(a: Point, b: Point, c: Point) -> Point {
    let (u, v) = ([0, 1, 2].map(|axis| b[axis] - a[axis]), [0, 1, 2].map(|axis| c[axis] - a[axis]));
    let cross = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
    let length = cross.iter().map(|part| part * part).sum::<f32>().sqrt();
    if length > 0.0 { cross.map(|part| part / length) } else { [0.0; 3] }
}

/// Every triangle of a GLB's scene, where its nodes put it.
fn triangles(glb: &[u8]) -> Result<Vec<[Point; 3]>, String> {
    let (gltf, data) = chunks(glb).ok_or("The model is not a GLB file")?;
    // Compressed or quantized geometry would read as noise.
    if let Some(needed) = gltf["extensionsRequired"].as_array().filter(|needed| !needed.is_empty()) {
        return Err(format!("The model needs glTF extensions that aren't supported: {}", json!(needed)));
    }
    let scene = &gltf["scenes"][gltf["scene"].as_u64().unwrap_or(0) as usize];
    let mut waiting: Vec<(usize, Matrix)> = indexes(&scene["nodes"]).map(|node| (node, IDENTITY)).collect();
    let (mut found, mut visited) = (Vec::new(), 0);
    while let Some((node, parent)) = waiting.pop() {
        visited += 1;
        if visited > MAX_NODES {
            return Err("The model has too many parts".into());
        }
        let node = &gltf["nodes"][node];
        let matrix = multiply(&parent, &local(node));
        waiting.extend(indexes(&node["children"]).map(|child| (child, matrix)));
        let Some(mesh) = node["mesh"].as_u64() else { continue };
        for primitive in gltf["meshes"][mesh as usize]["primitives"].as_array().into_iter().flatten() {
            // Mode 4 is plain triangles; lines and points don't print.
            if primitive["mode"].as_u64().unwrap_or(4) == 4 {
                primitive_triangles(&gltf, data, primitive, &matrix, &mut found).ok_or("The model's geometry could not be read")?;
            }
            if found.len() > MAX_TRIANGLES {
                return Err("The model is too detailed".into());
            }
        }
    }
    Ok(found)
}

fn chunks(glb: &[u8]) -> Option<(Value, &[u8])> {
    let mut rest = glb.strip_prefix(b"glTF")?.get(8..)?;
    let mut next = |kind: &[u8; 4]| {
        let length = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let chunk = rest.get(8..)?.get(..length).filter(|_| &rest[4..8] == kind)?;
        rest = &rest[8 + length..];
        Some(chunk)
    };
    let gltf = serde_json::from_slice(next(b"JSON")?).ok()?;
    Some((gltf, next(b"BIN\0")?))
}

fn indexes(list: &Value) -> impl Iterator<Item = usize> + '_ {
    list.as_array().into_iter().flatten().filter_map(Value::as_u64).map(|index| index as usize)
}

fn numbers<const N: usize>(list: &Value) -> Option<[f32; N]> {
    let list: Vec<f32> = list.as_array()?.iter().filter_map(Value::as_f64).map(|number| number as f32).collect();
    list.try_into().ok()
}

/// Where a node puts what is in it: its matrix, or its scale, rotation and translation.
fn local(node: &Value) -> Matrix {
    if let Some(matrix) = numbers::<16>(&node["matrix"]) {
        return matrix;
    }
    let [x, y, z, w] = numbers(&node["rotation"]).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let [sx, sy, sz] = numbers(&node["scale"]).unwrap_or([1.0; 3]);
    let [tx, ty, tz] = numbers(&node["translation"]).unwrap_or([0.0; 3]);
    [
        (1.0 - 2.0 * (y * y + z * z)) * sx,
        2.0 * (x * y + z * w) * sx,
        2.0 * (x * z - y * w) * sx,
        0.0,
        2.0 * (x * y - z * w) * sy,
        (1.0 - 2.0 * (x * x + z * z)) * sy,
        2.0 * (y * z + x * w) * sy,
        0.0,
        2.0 * (x * z + y * w) * sz,
        2.0 * (y * z - x * w) * sz,
        (1.0 - 2.0 * (x * x + y * y)) * sz,
        0.0,
        tx,
        ty,
        tz,
        1.0,
    ]
}

fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|at| (0..4).map(|part| a[part * 4 + at % 4] * b[at / 4 * 4 + part]).sum())
}

/// An accessor's component type and count, and the bytes of its elements, each `parts` components wide.
fn elements<'a>(gltf: &Value, data: &'a [u8], accessor: &Value, parts: usize) -> Option<(u64, Vec<&'a [u8]>)> {
    let accessor = &gltf["accessors"][accessor.as_u64()? as usize];
    let view = &gltf["bufferViews"][accessor["bufferView"].as_u64()? as usize];
    let kind = accessor["componentType"].as_u64()?;
    let width = parts
        * match kind {
            5121 => 1,
            5123 => 2,
            5125 | 5126 => 4,
            _ => return None,
        };
    let offset = |of: &Value| of["byteOffset"].as_u64().unwrap_or(0) as usize;
    let data = data.get(offset(view)..)?.get(..view["byteLength"].as_u64()? as usize)?.get(offset(accessor)..)?;
    let stride = view["byteStride"].as_u64().map_or(width, |stride| stride as usize).max(width);
    let count = accessor["count"].as_u64()? as usize;
    if count > MAX_TRIANGLES * 3 {
        return None;
    }
    Some((kind, (0..count).map(|index| data.get(index * stride..)?.get(..width)).collect::<Option<_>>()?))
}

fn primitive_triangles(gltf: &Value, data: &[u8], primitive: &Value, matrix: &Matrix, found: &mut Vec<[Point; 3]>) -> Option<()> {
    let (5126, positions) = elements(gltf, data, &primitive["attributes"]["POSITION"], 3)? else { return None };
    let place = |bytes: &[u8]| -> Option<Point> {
        let [x, y, z] = [0, 4, 8].map(|at| f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]));
        let point = [0, 1, 2].map(|row| matrix[row] * x + matrix[4 + row] * y + matrix[8 + row] * z + matrix[12 + row]);
        point.iter().all(|part| part.is_finite()).then_some(point)
    };
    let points = positions.into_iter().map(place).collect::<Option<Vec<Point>>>()?;
    let order: Vec<usize> = if primitive["indices"].is_null() {
        (0..points.len()).collect()
    } else {
        let (kind, indices) = elements(gltf, data, &primitive["indices"], 1)?;
        if kind == 5126 {
            return None;
        }
        indices.into_iter().map(|bytes| bytes.iter().rev().fold(0, |index, byte| index << 8 | usize::from(*byte))).collect()
    };
    // A mirrored part would come out inside out.
    let mirrored = {
        let m = matrix;
        m[0] * (m[5] * m[10] - m[6] * m[9]) - m[4] * (m[1] * m[10] - m[2] * m[9]) + m[8] * (m[1] * m[6] - m[2] * m[5]) < 0.0
    };
    for corners in order.as_chunks::<3>().0 {
        let (a, b, c) = (*points.get(corners[0])?, *points.get(corners[1])?, *points.get(corners[2])?);
        found.push(if mirrored { [a, c, b] } else { [a, b, c] });
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A GLB of one tetrahedron, 1 wide, 2 tall (Y) and 3 deep, in the node given.
    fn glb(mut node: Value, extra: Value) -> Vec<u8> {
        let points: [Point; 4] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 3.0]];
        let mut data: Vec<u8> = points.iter().flatten().flat_map(|part| part.to_le_bytes()).collect();
        data.extend([0u16, 2, 1, 0, 1, 3, 0, 3, 2, 1, 2, 3].iter().flat_map(|index| index.to_le_bytes()));
        node["mesh"] = json!(0);
        let mut gltf = json!({
            "scenes": [{ "nodes": [0] }], "nodes": [node],
            "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 }, "indices": 1 }] }],
            "accessors": [{ "bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3" }, { "bufferView": 1, "componentType": 5123, "count": 12, "type": "SCALAR" }],
            "bufferViews": [{ "buffer": 0, "byteLength": 48 }, { "buffer": 0, "byteOffset": 48, "byteLength": 24 }],
        });
        gltf.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let mut text = gltf.to_string().into_bytes();
        text.resize(text.len().next_multiple_of(4), b' ');
        let mut out = b"glTF".to_vec();
        out.extend(2u32.to_le_bytes());
        out.extend(((12 + 8 + text.len() + 8 + data.len()) as u32).to_le_bytes());
        for (kind, chunk) in [(b"JSON", &text), (b"BIN\0", &data)] {
            out.extend((chunk.len() as u32).to_le_bytes());
            out.extend(kind);
            out.extend(chunk);
        }
        out
    }

    fn floats(stl: &[u8]) -> Vec<Vec<f32>> {
        stl[84..].as_chunks::<50>().0.iter().map(|facet| facet[..48].as_chunks::<4>().0.iter().map(|part| f32::from_le_bytes(*part)).collect()).collect()
    }

    /// Six times the volume the facets enclose: positive when they all face out.
    fn volume(stl: &[u8]) -> f32 {
        floats(stl).iter().map(|f| f[3] * (f[7] * f[11] - f[8] * f[10]) - f[4] * (f[6] * f[11] - f[8] * f[9]) + f[5] * (f[6] * f[10] - f[7] * f[9])).sum()
    }

    #[test]
    fn a_model_stands_on_the_plate_at_the_height_asked() {
        let made = stl(&glb(json!({}), json!({})), 80.0).unwrap();
        assert_eq!(made.size, [40.0, 120.0, 80.0], "Y is up in the GLB, Z on the plate");
        assert_eq!((made.bytes.len(), &made.bytes[80..84]), (84 + 4 * 50, &4u32.to_le_bytes()[..]));
        let facets = floats(&made.bytes);
        let along = |axis: usize| facets.iter().flat_map(move |facet| [3, 6, 9].map(|at| facet[at + axis]));
        let ends = |axis: usize| (along(axis).fold(f32::INFINITY, f32::min), along(axis).fold(f32::NEG_INFINITY, f32::max));
        assert_eq!((ends(0), ends(1), ends(2)), ((-20.0, 20.0), (-60.0, 60.0), (0.0, 80.0)));
        assert!((volume(&made.bytes) - 40.0 * 120.0 * 80.0).abs() < 1.0);
    }

    #[test]
    fn nodes_place_their_parts_and_mirrored_ones_still_face_out() {
        // A quarter turn about X swaps height and depth.
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let turned = stl(&glb(json!({ "rotation": [half, 0, 0, half], "translation": [5, 5, 5] }), json!({})), 30.0).unwrap();
        assert!(turned.size.iter().zip([10.0, 20.0, 30.0]).all(|(size, wanted)| (size - wanted).abs() < 0.001), "{:?}", turned.size);
        let mirrored = stl(&glb(json!({ "scale": [-1, 1, 1] }), json!({})), 80.0).unwrap();
        assert!(volume(&mirrored.bytes) > 0.0);
        let nested = json!({ "scenes": [{ "nodes": [1] }], "nodes": [{ "mesh": 0, "scale": [2, 1, 1] }, { "children": [0], "scale": [2, 1, 1] }] });
        assert_eq!(stl(&glb(json!({}), nested), 80.0).unwrap().size, [160.0, 120.0, 80.0]);
    }

    #[test]
    fn a_file_it_cannot_read_is_refused() {
        let good = glb(json!({}), json!({}));
        for bad in [&b""[..], b"glTF", b"solid", &good[..40], &good[..good.len() - 1]] {
            assert!(stl(bad, 80.0).is_err());
        }
        assert!(stl(&glb(json!({}), json!({ "extensionsRequired": ["KHR_draco_mesh_compression"] })), 80.0).err().unwrap().contains("draco"));
        assert!(stl(&glb(json!({ "children": [0, 0] }), json!({})), 80.0).is_err(), "a node inside itself");
        assert!(stl(&glb(json!({ "scale": [1, 0, 1] }), json!({})), 80.0).is_err(), "flat");
        let beyond = json!({ "accessors": [{ "bufferView": 0, "componentType": 5126, "count": 2 }, { "bufferView": 1, "componentType": 5123, "count": 12 }] });
        assert!(stl(&glb(json!({}), beyond), 80.0).is_err(), "indices past the points");
    }

    #[test]
    fn the_key_only_goes_to_the_queue() {
        let queued = json!({ "status_url": "https://queue.fal.run/tripo3d/h3.1/requests/1/status", "response_url": "https://example.com/" });
        assert!(queue_url(&queued, "status_url").is_ok());
        assert!(queue_url(&queued, "response_url").is_err());
    }

    /// Makes one model, for about $0.10: FAL_KEY=<key> cargo test live_model -- --ignored
    #[test]
    #[ignore = "network, paid"]
    fn live_model() {
        let Ok(key) = std::env::var("FAL_KEY") else { return };
        let runtime = nanocode_executor::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let made = Models::new(key).unwrap().run("a small round teapot with a short spout").await.map_err(|failed| failed.message).unwrap();
            let made = stl(&crate::fetch::fetch(&made.mesh).await.unwrap().bytes, 100.0).unwrap();
            assert!((made.size[2] - 100.0).abs() < 0.01 && made.bytes.len() < 19 << 20);
        });
    }
}
