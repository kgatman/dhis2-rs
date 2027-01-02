//! Geometries as GeoJSON (`GeometrySerializer`), from the WKB that Java reads too.

use dhis_core_model::java::json::double_to_string;

/// `None` for what is not ported: more than two dimensions, and empty geometries.
pub fn geo_json(wkb: &[u8]) -> Option<String> {
    let mut reader = Reader(wkb);
    let json = reader.geometry()?;
    reader.0.is_empty().then_some(json)
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (bytes, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*bytes)
    }

    fn count(&mut self, little: bool) -> Option<u32> {
        let bytes = self.bytes()?;
        Some(match little {
            true => u32::from_le_bytes(bytes),
            false => u32::from_be_bytes(bytes),
        })
    }

    fn point(&mut self, little: bool) -> Option<String> {
        let mut number = || {
            let bytes = self.bytes()?;
            let number = match little {
                true => f64::from_le_bytes(bytes),
                false => f64::from_be_bytes(bytes),
            };
            number.is_finite().then(|| double_to_string(number))
        };
        Some(format!("[{},{}]", number()?, number()?))
    }

    /// A list that is not empty.
    fn list(
        &mut self,
        little: bool,
        mut item: impl FnMut(&mut Self) -> Option<String>,
    ) -> Option<String> {
        let count = self.count(little).filter(|n| *n > 0)?;
        let mut items = Vec::new();
        for _ in 0..count {
            items.push(item(self)?);
        }
        Some(format!("[{}]", items.join(",")))
    }

    fn line(&mut self, little: bool) -> Option<String> {
        self.list(little, |r| r.point(little))
    }

    /// The type and the coordinates.
    fn shape(&mut self) -> Option<(&'static str, String)> {
        let little = self.bytes::<1>()? == [1];
        Some(match self.count(little)? {
            1 => ("Point", self.point(little)?),
            2 => ("LineString", self.line(little)?),
            3 => ("Polygon", self.list(little, |r| r.line(little))?),
            kind @ 4..=6 => {
                let (name, of) = match kind {
                    4 => ("MultiPoint", "Point"),
                    5 => ("MultiLineString", "LineString"),
                    _ => ("MultiPolygon", "Polygon"),
                };
                let coordinates = self.list(little, |r| {
                    r.shape().filter(|(kind, _)| *kind == of).map(|(_, c)| c)
                })?;
                (name, coordinates)
            }
            _ => return None,
        })
    }

    fn geometry(&mut self) -> Option<String> {
        let (kind, coordinates) = self.shape()?;
        Some(format!(
            r#"{{"type":"{kind}","coordinates":{coordinates}}}"#
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(kind: u32, parts: &[Vec<u8>]) -> Vec<u8> {
        let mut wkb = vec![1];
        wkb.extend(kind.to_le_bytes());
        wkb.extend((parts.len() as u32).to_le_bytes());
        wkb.extend(parts.concat());
        wkb
    }

    fn point(x: f64, y: f64) -> Vec<u8> {
        [x.to_le_bytes(), y.to_le_bytes()].concat()
    }

    #[test]
    fn numbers_as_java_writes_them() {
        let mut wkb = vec![1, 1, 0, 0, 0];
        wkb.extend(point(28.0, -1.0e-5));
        let json = r#"{"type":"Point","coordinates":[28.0,-1.0E-5]}"#;
        assert_eq!(geo_json(&wkb).as_deref(), Some(json));
        assert_eq!(geo_json(&wkb[..20]), None);
        wkb.push(0);
        assert_eq!(geo_json(&wkb), None);
    }

    #[test]
    fn nested_lists() {
        let ring = [
            3u32.to_le_bytes().to_vec(),
            point(1.0, 2.0),
            point(3.5, 4.0),
            point(1.0, 2.0),
        ];
        let polygon = shape(3, &[ring.concat()]);
        let coordinates = "[[[1.0,2.0],[3.5,4.0],[1.0,2.0]]]";
        let json = format!(r#"{{"type":"Polygon","coordinates":{coordinates}}}"#);
        assert_eq!(geo_json(&polygon), Some(json));
        let json = format!(r#"{{"type":"MultiPolygon","coordinates":[{coordinates}]}}"#);
        assert_eq!(geo_json(&shape(6, &[polygon])), Some(json));
        assert_eq!(geo_json(&shape(3, &[])), None);
    }
}
