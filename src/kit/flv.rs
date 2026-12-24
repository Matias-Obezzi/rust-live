//! FLV: el formato en que viaja el stream adentro de la PC. El estudio puede mandar el mismo video en varias calidades: las de más
//! llevan sus kbps en el campo de la pista, que en FLV va siempre en 0.
use std::io::Read;
use std::sync::Arc;

pub const HEADER: &[u8] = b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Part {
    /// Config del códec.
    Header,
    Key,
    Frame,
    Skip,
    /// Video en otra calidad: va con el principal, pero no decide nada. Qué es lo dice `kind`.
    Alt,
    /// Empieza otro tramo: los tiempos siguen de corrido desde el próximo cuadro clave.
    Resync,
    /// Se cortó la entrada.
    Cut,
    /// Hay que cerrar los destinos.
    End,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Tag {
    pub typ: u8,
    pub ts: i64,
    pub data: Arc<[u8]>,
    pub part: Part,
    /// 0: el video principal, o lo que no es video.
    pub kbps: u32,
}

impl Tag {
    pub fn new(typ: u8, ts: i64, data: &[u8]) -> Tag {
        Tag { typ, ts, data: data.into(), part: part(typ, data), kbps: 0 }
    }
    pub fn mark(part: Part) -> Tag {
        Tag { typ: 0, ts: 0, data: [].into(), part, kbps: 0 }
    }
    /// El mismo, como video de esa calidad.
    pub fn of(self, kbps: u32) -> Tag {
        let part = if kbps > 0 && self.typ == 9 && self.part != Part::Skip { Part::Alt } else { self.part };
        Tag { kbps, part, ..self }
    }
    /// Config, cuadro clave o cuadro, sea de la calidad que sea.
    pub fn kind(&self) -> Part {
        if self.part == Part::Alt { part(self.typ, &self.data) } else { self.part }
    }
    /// Cuánto ocupa.
    pub fn size(&self) -> i64 {
        self.data.len() as i64 + 15
    }
    pub fn bytes(&self, ts: i64) -> Vec<u8> {
        let (n, ts) = (self.data.len() as u32, ts as u32);
        let mut b = Vec::with_capacity(self.data.len() + 15);
        b.push(self.typ);
        b.extend(&n.to_be_bytes()[1..]);
        b.extend(&ts.to_be_bytes()[1..]);
        b.push((ts >> 24) as u8);
        b.extend(&self.kbps.to_be_bytes()[1..]);
        b.extend(&self.data[..]);
        b.extend((11 + n).to_be_bytes());
        b
    }
    /// Audio de una pista que no es la principal: la del VOD de Twitch.
    pub fn extra(&self) -> bool {
        self.typ == 8 && self.data.len() > 6 && self.data[0] == 0x95 && self.data[6] != 0
    }
    /// Tipo, pista, clase de config y calidad: cada una lleva su config y sus tiempos aparte.
    pub fn track(&self) -> Track {
        if self.extra() { (self.typ, self.data[6], self.data[1] & 0x0F, 0) } else { (self.typ, 0, 0, self.kbps) }
    }
}

pub type Track = (u8, u8, u8, u32);

fn part(typ: u8, d: &[u8]) -> Part {
    if d.len() < 2 {
        return Part::Skip;
    }
    match typ {
        // info de video o fin de secuencia: cortaría el stream en Twitch
        9 if d[0] >> 4 == 5 || (d[0] & 0x0F == 7 && d[1] == 2) => Part::Skip,
        9 if d[0] & 0x0F == 7 && d[1] == 0 => Part::Header,
        9 if d[0] >> 4 == 1 => Part::Key,
        9 => Part::Frame,
        // Enhanced RTMP: así llega la pista del VOD de Twitch
        8 if d[0] >> 4 == 9 => match if d[0] & 0x0F == 5 { d[1] & 0x0F } else { d[0] & 0x0F } {
            0 | 4 => Part::Header,
            1 => Part::Frame,
            _ => Part::Skip,
        },
        8 if d[0] >> 4 == 10 && d[1] == 0 => Part::Header,
        8 => Part::Frame,
        18 => Part::Header, // las medidas del video
        _ => Part::Skip,
    }
}

/// Los tags de un FLV, hasta que se corta.
pub struct Reader<R>(R);

impl<R: Read> Reader<R> {
    pub fn new(mut r: R) -> Option<Reader<R>> {
        let mut h = [0; 13];
        (r.read_exact(&mut h).is_ok() && &h[..3] == b"FLV").then_some(Reader(r))
    }
    /// Los tags sueltos, sin el encabezado del archivo.
    pub fn bare(r: R) -> Reader<R> {
        Reader(r)
    }
}

impl<R: Read> Iterator for Reader<R> {
    type Item = Tag;
    fn next(&mut self) -> Option<Tag> {
        let mut h = [0; 11];
        self.0.read_exact(&mut h).ok()?;
        let mut data = vec![0; u32::from_be_bytes([0, h[1], h[2], h[3]]) as usize + 4];
        self.0.read_exact(&mut data).ok()?;
        data.truncate(data.len() - 4);
        Some(Tag::new(h[0], u32::from_be_bytes([h[7], h[4], h[5], h[6]]) as i64, &data).of(u32::from_be_bytes([0, h[8], h[9], h[10]])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_it_writes() {
        let t = Tag::new(9, 0x01020304, b"\x17\x01abc");
        let file = [HEADER, &t.bytes(t.ts), &t.bytes(7)[..10]].concat();
        let all: Vec<Tag> = Reader::new(&file[..]).unwrap().collect();
        assert_eq!(all, [t.clone()]); // el último está cortado
        assert_eq!(t.part, Part::Key);
        let low = t.of(2500);
        let back = Reader::bare(&low.bytes(low.ts)[..]).next().unwrap();
        assert!(back == low && back.part == Part::Alt && back.kind() == Part::Key && back.track() == (9, 0, 0, 2500));
    }

    #[test]
    fn vod_track_goes_apart() {
        let (cfg, frame) = (Tag::new(8, 0, b"\x95\x00mp4a\x01\x11\x90"), Tag::new(8, 0, b"\x95\x01mp4a\x01\x21"));
        assert!(cfg.part == Part::Header && frame.part == Part::Frame && frame.extra());
        let main = Tag::new(8, 0, b"\xaf\x00\x11\x90");
        assert!(!main.extra() && main.track() == (8, 0, 0, 0) && cfg.track() != main.track());
    }
}
