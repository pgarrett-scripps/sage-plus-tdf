use sage_plus_tdf::{DecodeBuffers, ErrorKind, Limits, LineSpectrum, ProfileSpectrum, TsfReader};
use std::path::{Path, PathBuf};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tsf.d")
}

fn copy(dir: &Path) {
    for name in ["analysis.tsf", "analysis.tsf_bin"] {
        std::fs::copy(fixture().join(name), dir.join(name)).unwrap();
    }
}

#[test]
fn reads_frames_line_spectra_and_precursors() {
    let reader = TsfReader::open(fixture()).unwrap();
    assert!(reader.has_line_spectra());
    let levels: Vec<_> = reader.frames().map(|f| (f.id, f.ms_level())).collect();
    assert_eq!(levels, [(1, 1), (2, 2), (3, 2)]);
    assert_eq!(reader.frame(3).unwrap().binary_offset, None);

    let spectrum = reader.read_line_spectrum(1).unwrap();
    assert_eq!(
        spectrum.indices,
        [221.5, 77259.97916666667, 227807.9090909091]
    );
    assert_eq!(spectrum.intensities, [10.0, 250.5, 3.25]);
    let second = reader.read_line_spectrum(2).unwrap();
    assert_eq!(second.indices, [1000.25, 2000.5]);
    assert_eq!(second.intensities, [7.0, 8.0]);
    let empty = reader.read_line_spectrum(3).unwrap();
    assert!(empty.indices.is_empty() && empty.intensities.is_empty());

    let msms = reader.frame_msms_info().unwrap();
    assert_eq!(msms.len(), 2);
    assert_eq!(msms[0].frame, 2);
    assert_eq!(msms[0].parent, Some(1));
    assert_eq!(msms[0].trigger_mass, 44.99850455681751);
    assert_eq!(msms[0].isolation_width, 2.0);
    assert_eq!(msms[0].precursor_charge, None);
    assert_eq!(msms[0].collision_energy, Some(-20.0));
    assert_eq!(msms[1].precursor_charge, Some(2));
}

#[test]
fn model_type_2_matches_bruker_sdk_centroids() {
    // m/z the Bruker SDK reported for these indices (ProteoWizard reference mzML).
    let sdk = [20.155193851563446, 111.04787914506481, 499.86573762004514];
    let reader = TsfReader::open(fixture()).unwrap();
    let model = reader.mz_model(1).unwrap();
    let spectrum = reader.read_line_spectrum(1).unwrap();
    for (index, expected) in spectrum.indices.iter().zip(sdk) {
        let mz = model.mz(*index).unwrap();
        assert!(
            ((mz - expected) / expected).abs() < 1e-9,
            "{mz} vs {expected}"
        );
    }
    // The uncalibrated linear scale timsrust applies is off by ppm.
    let linear = reader.linear_mz_scale().unwrap().mz(spectrum.indices[2]);
    assert!(((linear - sdk[2]) / sdk[2]).abs() > 1e-6);
    // Frame 3 uses a ModelType 1 calibration.
    let model = reader.mz_model(3).unwrap();
    let mz = model.mz(100_000.0).unwrap();
    assert!((model.tof_index(mz).unwrap() - 100_000.0).abs() < 1e-6);
    assert_eq!(
        reader.mz_model(99).unwrap_err().kind(),
        ErrorKind::CorruptData
    );
}

#[test]
fn rejects_tdf_directories_and_parents() {
    let tdf = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/synthetic.d");
    for path in [tdf, fixture().parent().unwrap().to_path_buf()] {
        let error = TsfReader::open(path).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::Unsupported);
    }
}

#[test]
fn rejects_line_spectra_inconsistent_with_metadata() {
    let dir = tempfile::tempdir().unwrap();
    copy(dir.path());
    let bin = dir.path().join("analysis.tsf_bin");
    let original = std::fs::read(&bin).unwrap();

    // A compressed length past the block.
    let mut bytes = original.clone();
    let block = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    bytes[4..8].copy_from_slice(&(block - 7).to_le_bytes());
    std::fs::write(&bin, &bytes).unwrap();
    let reader = TsfReader::open(dir.path()).unwrap();
    let error = reader.read_line_spectrum(1).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::CorruptData);
    assert!(error.contexts().any(|context| context.frame_id == Some(1)));

    // A binary file truncated inside the last line spectrum (16 profile bytes follow it).
    std::fs::write(&bin, &original[..original.len() - 17]).unwrap();
    let reader = TsfReader::open(dir.path()).unwrap();
    assert!(reader.read_line_spectrum(1).is_ok());
    assert_eq!(
        reader.read_line_spectrum(2).unwrap_err().kind(),
        ErrorKind::CorruptData
    );
    std::fs::write(&bin, &original[..4]).unwrap();
    assert_eq!(
        TsfReader::open(dir.path()).err().unwrap().kind(),
        ErrorKind::CorruptData
    );
}

#[test]
fn enforces_limits_and_line_spectra_flag() {
    let limits = Limits {
        max_decompressed_bytes: 24,
        ..Limits::default()
    };
    let reader = TsfReader::with_limits(fixture(), limits).unwrap();
    assert_eq!(
        reader.read_line_spectrum(1).unwrap_err().kind(),
        ErrorKind::ResourceLimit
    );
    assert!(reader.read_line_spectrum(2).is_ok());

    let dir = tempfile::tempdir().unwrap();
    copy(dir.path());
    let error = {
        // Rename the HasLineSpectra key in place, keeping its length.
        let path = dir.path().join("analysis.tsf");
        let mut bytes = std::fs::read(&path).unwrap();
        let key = b"HasLineSpectra";
        let at = bytes
            .windows(key.len())
            .position(|w| w == key)
            .expect("flag key");
        bytes[at..at + key.len()].copy_from_slice(b"HasLineSpectrX");
        std::fs::write(&path, bytes).unwrap();
        TsfReader::open(dir.path())
            .unwrap()
            .read_line_spectrum(1)
            .unwrap_err()
    };
    assert_eq!(error.kind(), ErrorKind::Unsupported);
}

#[test]
fn reports_a_malformed_line_spectra_flag_as_corrupt_data() {
    let dir = tempfile::tempdir().unwrap();
    copy(dir.path());
    // Overwrite the stored value of HasLineSpectra, keeping its length.
    let path = dir.path().join("analysis.tsf");
    let mut bytes = std::fs::read(&path).unwrap();
    let row = b"HasLineSpectra1";
    let at = bytes
        .windows(row.len())
        .position(|w| w == row)
        .expect("flag value");
    bytes[at + row.len() - 1] = b'x';
    std::fs::write(&path, bytes).unwrap();

    let reader = TsfReader::open(dir.path()).unwrap();
    assert!(!reader.has_line_spectra());
    assert_eq!(
        reader.read_line_spectrum(1).unwrap_err().kind(),
        ErrorKind::CorruptData
    );
}

#[test]
fn reader_is_shareable_across_threads() {
    let reader = TsfReader::open(fixture()).unwrap();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for id in [1, 2, 3] {
                    reader.read_line_spectrum(id).unwrap();
                }
            });
        }
    });
}

/// Set `SAGE_PLUS_TSF_URINE` to the ProteoWizard `timsTOF_autoMSMS_Urine_50s_neg.d`.
#[test]
fn reads_real_tsf_run_when_available() {
    let Some(path) = std::env::var_os("SAGE_PLUS_TSF_URINE") else {
        println!("skipped: SAGE_PLUS_TSF_URINE is not set");
        return;
    };
    let reader = TsfReader::open(path).unwrap();
    assert_eq!(reader.frames().count(), 50);
    let mut peaks = 0;
    for frame in reader.frames() {
        let spectrum = reader.read_line_spectrum(frame.id).unwrap();
        assert_eq!(Some(spectrum.indices.len()), frame.peak_count);
        assert!(spectrum.indices.is_sorted());
        reader.mz_model(frame.id).unwrap();
        peaks += spectrum.indices.len();
    }
    assert_eq!(peaks, 70_265);
    assert_eq!(reader.frame_msms_info().unwrap().len(), 30);
}

#[test]
fn read_line_spectrum_into_reuses_buffers_and_matches_read_line_spectrum() {
    let reader = TsfReader::open(fixture()).unwrap();
    let mut data = Vec::new();
    let mut spectrum = LineSpectrum::default();
    reader
        .read_line_spectrum_into(1, &mut data, &mut spectrum)
        .unwrap();
    let capacities = (data.capacity(), spectrum.indices.capacity());
    assert!(capacities.0 > 0 && capacities.1 > 0);
    for _ in 0..3 {
        reader
            .read_line_spectrum_into(1, &mut data, &mut spectrum)
            .unwrap();
        assert_eq!(spectrum, reader.read_line_spectrum(1).unwrap());
        // Re-reading a spectrum reuses the buffers instead of allocating again.
        assert_eq!((data.capacity(), spectrum.indices.capacity()), capacities);
    }
    // Frame 3 has no binary offset and no peaks, so the buffers come back empty.
    for id in [2, 3, 1] {
        reader
            .read_line_spectrum_into(id, &mut data, &mut spectrum)
            .unwrap();
        assert_eq!(spectrum, reader.read_line_spectrum(id).unwrap());
    }
    // A failed read leaves both buffers usable for the next spectrum.
    assert!(
        reader
            .read_line_spectrum_into(9, &mut data, &mut spectrum)
            .is_err()
    );
    reader
        .read_line_spectrum_into(2, &mut data, &mut spectrum)
        .unwrap();
    assert_eq!(spectrum, reader.read_line_spectrum(2).unwrap());
}

#[test]
fn read_line_spectrum_into_buffers_reuses_the_decoded_buffer() {
    let reader = TsfReader::open(fixture()).unwrap();
    let mut buffers = DecodeBuffers::default();
    let mut spectrum = LineSpectrum::default();
    reader
        .read_line_spectrum_into_buffers(1, &mut buffers, &mut spectrum)
        .unwrap();
    let capacities = (buffers.compressed.capacity(), buffers.decoded.capacity());
    assert!(capacities.0 > 0 && capacities.1 > 0);
    for _ in 0..3 {
        reader
            .read_line_spectrum_into_buffers(1, &mut buffers, &mut spectrum)
            .unwrap();
        assert_eq!(spectrum, reader.read_line_spectrum(1).unwrap());
        assert_eq!(
            (buffers.compressed.capacity(), buffers.decoded.capacity()),
            capacities
        );
    }
    for id in [2, 3, 1] {
        reader
            .read_line_spectrum_into_buffers(id, &mut buffers, &mut spectrum)
            .unwrap();
        assert_eq!(spectrum, reader.read_line_spectrum(id).unwrap());
    }
    assert!(
        reader
            .read_line_spectrum_into_buffers(9, &mut buffers, &mut spectrum)
            .is_err()
    );
    reader
        .read_line_spectrum_into_buffers(2, &mut buffers, &mut spectrum)
        .unwrap();
    assert_eq!(spectrum, reader.read_line_spectrum(2).unwrap());
}

/// One Zstandard frame of raw (stored) blocks, so a test needs no encoder.
fn stored_zstandard(data: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0xa0];
    frame.extend((data.len() as u32).to_le_bytes());
    let chunks: Vec<&[u8]> = data.chunks(128 * 1024).collect();
    for (i, chunk) in chunks.iter().enumerate() {
        let last = u32::from(i + 1 == chunks.len());
        frame.extend(&((chunk.len() as u32) << 3 | last).to_le_bytes()[..3]);
        frame.extend(*chunk);
    }
    frame
}

#[test]
fn profile_spectra_decode_byte_planes_to_nonzero_samples() {
    // The synthetic run records 402,280 digitizer samples and stores 16 zero
    // bytes as each frame's profile, which is not a Zstandard frame.
    let reader = TsfReader::open(fixture()).unwrap();
    assert!(reader.has_profile_spectra());
    let error = reader.read_profile_spectrum(1).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::CorruptData);

    // Rewrite frame 1's block with a real profile behind its line spectrum.
    let bytes = std::fs::read(fixture().join("analysis.tsf_bin")).unwrap();
    let line = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    let samples = 402_280;
    let mut values = vec![0u32; samples];
    values[8] = 16;
    values[221] = 0x0102_0304;
    values[samples - 1] = 7;
    let planes: Vec<u8> = (0..4)
        .flat_map(|k| values.iter().map(move |v| v.to_le_bytes()[k]))
        .collect();
    let profile = stored_zstandard(&planes);
    let mut binary = Vec::new();
    binary.extend(((8 + line + profile.len()) as u32).to_le_bytes());
    binary.extend((line as u32).to_le_bytes());
    binary.extend(&bytes[8..8 + line]);
    binary.extend(&profile);
    let temp = tempfile::tempdir().unwrap();
    std::fs::copy(
        fixture().join("analysis.tsf"),
        temp.path().join("analysis.tsf"),
    )
    .unwrap();
    std::fs::write(temp.path().join("analysis.tsf_bin"), &binary).unwrap();
    let reader = TsfReader::open(temp.path()).unwrap();
    let spectrum = reader.read_profile_spectrum(1).unwrap();
    assert_eq!(spectrum.frame_id, 1);
    assert_eq!(spectrum.indices, [8, 221, samples as u32 - 1]);
    assert_eq!(spectrum.intensities, [16, 0x0102_0304, 7]);
    // The line spectrum in the same block still reads.
    assert_eq!(reader.read_line_spectrum(1).unwrap().indices.len(), 3);

    // A block that claims bytes past the end of the file is refused.
    let cut = &binary[..binary.len() - 1];
    std::fs::write(temp.path().join("analysis.tsf_bin"), cut).unwrap();
    let reader = TsfReader::open(temp.path()).unwrap();
    assert_eq!(
        reader.read_profile_spectrum(1).unwrap_err().kind(),
        ErrorKind::CorruptData
    );
    // So is a decoded length other than DigitizerNumSamples * 4.
    let short = stored_zstandard(&planes[..planes.len() - 4]);
    let mut binary = Vec::new();
    binary.extend(((8 + line + short.len()) as u32).to_le_bytes());
    binary.extend((line as u32).to_le_bytes());
    binary.extend(&bytes[8..8 + line]);
    binary.extend(&short);
    std::fs::write(temp.path().join("analysis.tsf_bin"), &binary).unwrap();
    let reader = TsfReader::open(temp.path()).unwrap();
    assert_eq!(
        reader.read_profile_spectrum(1).unwrap_err().kind(),
        ErrorKind::CorruptData
    );
    // A limit below the decoded size is a resource limit, not corruption.
    let limits = Limits {
        max_decompressed_bytes: samples * 4 - 1,
        ..Default::default()
    };
    let reader = TsfReader::with_limits(temp.path(), limits).unwrap();
    assert_eq!(
        reader.read_profile_spectrum(1).unwrap_err().kind(),
        ErrorKind::ResourceLimit
    );
}

/// Set `SAGE_PLUS_PWIZ_BRUKER` to ProteoWizard's
/// `pwiz/data/vendor_readers/Bruker/Reader_Bruker_Test.data` (Apache-2.0).
/// The nonzero sample counts and intensity sums are those of the profile
/// spectra msconvert writes in that directory's reference mzML files
/// (`timsTOF_autoMSMS_Urine_50s_neg.mzML`, `20percLaser_100fold_1_0_H6_MS.mzML`),
/// which also hold zero points around each run of nonzero samples.
#[test]
fn profile_spectra_match_msconvert_when_available() {
    let Some(root) = std::env::var_os("SAGE_PLUS_PWIZ_BRUKER") else {
        println!("skipped: SAGE_PLUS_PWIZ_BRUKER is not set");
        return;
    };
    let root = PathBuf::from(root);
    for (name, spectra, points, sum) in [
        ("timsTOF_autoMSMS_Urine_50s_neg.d", 50, 199_432, 6_517_474),
        ("20percLaser_100fold_1_0_H6_MS.d", 1, 117_464, 4_215_855),
    ] {
        let reader = TsfReader::open(root.join(name)).unwrap();
        assert!(reader.has_profile_spectra(), "{name}");
        let mut buffers = DecodeBuffers::default();
        let mut spectrum = ProfileSpectrum::default();
        let (mut count, mut total, mut frames) = (0usize, 0u64, 0usize);
        let ids: Vec<u64> = reader.frames().map(|frame| frame.id).collect();
        for id in ids {
            reader
                .read_profile_spectrum_into_buffers(id, &mut buffers, &mut spectrum)
                .unwrap();
            let info = reader.frame(id).unwrap();
            let max = spectrum.intensities.iter().max().copied().unwrap_or(0);
            assert_eq!(Some(f64::from(max)), info.max_intensity, "{name} {id}");
            count += spectrum.indices.len();
            total += spectrum
                .intensities
                .iter()
                .map(|&i| u64::from(i))
                .sum::<u64>();
            frames += 1;
        }
        assert_eq!((frames, count, total), (spectra, points, sum), "{name}");
    }
    // The sample index is the TOF index: msconvert's first nonzero point of
    // the urine run's frame 1 is sample 8 at m/z 20.004967 (32-bit float).
    let reader = TsfReader::open(root.join("timsTOF_autoMSMS_Urine_50s_neg.d")).unwrap();
    let spectrum = reader.read_profile_spectrum(1).unwrap();
    assert_eq!(spectrum.indices[..2], [8, 40]);
    let model = reader.mz_model(1).unwrap();
    assert!((model.mz(8.0).unwrap() - 20.004_966_735_839_844).abs() < 1e-5);
    assert!((model.mz(40.0).unwrap() - 20.027_446_746_826_172).abs() < 1e-5);
}
