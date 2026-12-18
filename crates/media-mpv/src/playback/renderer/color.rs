use video_frame::yuv::{Color, Hdr10, Matrix, Primaries, Range, Transfer};

#[repr(C)]
pub(super) struct Description {
    primaries: u32,
    transfer: u32,
    matrix: u32,
    range: u32,
    chroma_x: f32,
    chroma_y: f32,
    mastering_primaries: [f32; 8],
    min_luma: f32,
    max_luma: f32,
    max_cll: f32,
    max_fall: f32,
}
impl Description {
    pub(super) fn color(&self) -> Option<Color> {
        if ![self.chroma_x, self.chroma_y]
            .into_iter()
            .all(|offset| (-0.5..=0.5).contains(&offset))
        {
            return None;
        }
        let primaries = match self.primaries {
            1 => Primaries::Bt709,
            2 => Primaries::Bt2020,
            3 => Primaries::Bt601_525,
            4 => Primaries::Bt601_625,
            _ => return None,
        };
        let transfer = match self.transfer {
            1 => Transfer::Bt1886,
            2 => Transfer::Pq,
            3 => Transfer::Srgb,
            4 => Transfer::Gamma22,
            _ => return None,
        };
        let matrix = match self.matrix {
            1 => Matrix::Bt709,
            2 => Matrix::Bt2020,
            3 => Matrix::Bt601,
            _ => return None,
        };
        if transfer == Transfer::Pq && (matrix != Matrix::Bt2020 || primaries != Primaries::Bt2020) {
            return None;
        }
        let range = match self.range {
            1 => Range::Limited,
            2 => Range::Full,
            _ => return None,
        };
        Some(Color {
            primaries,
            transfer,
            matrix,
            range,
            chroma_offset: [self.chroma_x, self.chroma_y],
            hdr: Hdr10 {
                mastering_primaries: self.mastering_primaries,
                min_luma: self.min_luma,
                max_luma: self.max_luma,
                max_cll: self.max_cll,
                max_fall: self.max_fall,
            },
        })
    }
}
