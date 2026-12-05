use super::image_decode::{page_bitmap, ImagePreview};
use anyhow::{ensure, Context, Result};
use std::path::Path;
use windows::{
    core::HSTRING,
    Data::Pdf::{PdfDocument, PdfPageRenderOptions},
    Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, BitmapTransform, ColorManagementMode,
        ExifOrientationMode,
    },
    Storage::{StorageFile, Streams::InMemoryRandomAccessStream},
    Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
};

pub(super) struct Page {
    pub index: u32,
    pub count: u32,
    pub image: ImagePreview,
}

pub(super) fn render(path: &Path, index: u32) -> Result<Page> {
    let path = path.to_path_buf();
    std::thread::Builder::new()
        .name("zsdesk-pdf-page".into())
        .spawn(move || {
            unsafe { RoInitialize(RO_INIT_MULTITHREADED) }?;
            struct Apartment;
            impl Drop for Apartment {
                fn drop(&mut self) {
                    unsafe {
                        RoUninitialize();
                    }
                }
            }
            let _apartment = Apartment;
            let file =
                StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))?.join()?;
            let document = PdfDocument::LoadFromFileAsync(&file)?.join()?;
            let count = document.PageCount()?;
            ensure!(index < count, "PDF page is outside the document");
            let page = document.GetPage(index)?;
            let size = page.Size()?;
            ensure!(
                size.Width.is_finite()
                    && size.Height.is_finite()
                    && size.Width > 0.0
                    && size.Height > 0.0,
                "Invalid PDF page size"
            );
            let scale = 1600.0 / f64::from(size.Width.max(size.Height));
            let options = PdfPageRenderOptions::new()?;
            options.SetDestinationWidth(
                (f64::from(size.Width) * scale).round().clamp(1.0, 1600.0) as u32,
            )?;
            options.SetDestinationHeight(
                (f64::from(size.Height) * scale).round().clamp(1.0, 1600.0) as u32,
            )?;
            let stream = InMemoryRandomAccessStream::new()?;
            page.RenderWithOptionsToStreamAsync(&stream, &options)?
                .join()?;
            page.Close()?;
            stream.Seek(0)?;
            let decoder = BitmapDecoder::CreateAsync(&stream)?.join()?;
            let (w, h) = (decoder.PixelWidth()?, decoder.PixelHeight()?);
            ensure!(
                w <= 1600 && h <= 1600,
                "PDF raster exceeds requested dimensions"
            );
            let pixels = decoder
                .GetPixelDataTransformedAsync(
                    BitmapPixelFormat::Bgra8,
                    BitmapAlphaMode::Ignore,
                    &BitmapTransform::new()?,
                    ExifOrientationMode::IgnoreExifOrientation,
                    ColorManagementMode::DoNotColorManage,
                )?
                .join()?
                .DetachPixelData()?;
            Ok(Page {
                index,
                count,
                image: page_bitmap(w, h, pixels.to_vec())?,
            })
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("PDF rendering thread failed"))?
        .context("Windows PDF renderer")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Requires the Windows.Data.Pdf runtime class to be registered"]
    fn two_real_pdf_pages_render_and_release_source() -> Result<()> {
        use std::{fmt::Write, fs};
        let file =
            std::env::temp_dir().join(format!("zsdesk-two-pages-{}.pdf", std::process::id()));
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        let content = "1 0 0 rg 0 0 100 100 re f";
        for (i,object) in [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 150] /Resources << >> /Contents 5 0 R >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 150 100] /Resources << >> /Contents 5 0 R >>".into(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream",content.len())
        ].iter().enumerate(){offsets.push(pdf.len());writeln!(pdf,"{} 0 obj\n{object}\nendobj",i+1)?;}
        let offset = pdf.len();
        writeln!(pdf, "xref\n0 6\n0000000000 65535 f ")?;
        for address in offsets {
            writeln!(pdf, "{address:010} 00000 n ")?;
        }
        writeln!(
            pdf,
            "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{offset}\n%%EOF"
        )?;
        fs::write(&file, pdf)?;
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let _cleanup = Cleanup(file.clone());
        let first = render(&file, 0)?;
        let last = render(&file, 1)?;
        assert_eq!((first.count, last.index), (2, 1));
        assert!(first.image.height > first.image.width && last.image.width > last.image.height);
        assert!(last
            .image
            .pixels
            .chunks_exact(4)
            .any(|p| p[2] > 200 && p[0] < 50 && p[1] < 50));
        let new = file.with_extension("renamed.pdf");
        fs::rename(&file, &new)?;
        fs::remove_file(new)?;
        Ok(())
    }
}
