use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read},
    net::UdpSocket,
    path::{Path, PathBuf},
};

macro_rules! strict {
    ($name:ident {$($field:ident:$ty:ty),* $(,)?}) => {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct $name { $($field:$ty),* }
    }
}
strict!(Scenario{schema_version:u8,id:String,mode:String,fixture:Fixture,input:Input,output:Output,run:Run,metrics:Vec<String>,report:Report});
strict!(Fixture {
    manifest: PathBuf,
    playback: String,
    sample_rate_hz: u32,
    channels: u16
});
strict!(Input {
    r#type: String,
    name: String
});
strict!(Output {
    r#type: String,
    bind: String,
    port: u16,
    address: String,
    text_argument: u8,
    completion: String
});
strict!(Run {
    warmup_samples: u16,
    repetitions: u16,
    timeout_ms: u32,
    inter_trial_ms: u32,
    seed: u64
});
strict!(Report{retain_audio:bool,retain_transcripts:bool,formats:Vec<String>});
strict!(Audio {
    id: String,
    path: PathBuf,
    sha256: String,
    rate_hz: u32,
    channels: u16,
    end_frame_exclusive: u32,
    license: String
});

fn valid_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn require(ok: bool, msg: &str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidData, msg.to_owned()))
    }
}

fn read(file: File, max: u64) -> io::Result<Vec<u8>> {
    require(file.metadata()?.is_file(), "expected a regular file")?;
    let mut data = vec![];
    file.take(max + 1).read_to_end(&mut data)?;
    require(data.len() as u64 <= max, "input exceeds size limit")?;
    Ok(data)
}

fn validate(path: &Path) -> io::Result<(Scenario, usize)> {
    let path = path.canonicalize()?;
    let root = File::open(
        path.parent()
            .ok_or_else(|| io::Error::other("missing scenario directory"))?,
    )?;
    let child = |p: &Path| -> io::Result<File> {
        Ok(openat2(
            &root,
            p,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS,
        )?
        .into())
    };
    let data = read(File::open(path)?, 65536)?;
    let s: Scenario =
        serde_saphyr::from_slice(&data).map_err(|_| io::Error::other("invalid scenario YAML"))?;
    require(
        s.schema_version == 1 && valid_id(&s.id) && s.mode == "black_box",
        "unsupported scenario",
    )?;
    require(
        s.fixture.playback == "realtime"
            && s.fixture.sample_rate_hz == 48000
            && s.fixture.channels == 1
            && s.input.r#type == "virtual_microphone"
            && !s.input.name.trim().is_empty(),
        "invalid input",
    )?;
    let o = &s.output;
    require(
        o.r#type == "osc"
            && o.bind == "127.0.0.1"
            && o.port != 0
            && o.address == "/chatbox/input"
            && o.text_argument == 0
            && o.completion == "first_matching_message",
        "invalid OSC configuration",
    )?;
    require(
        !s.report.retain_audio
            && !s.report.retain_transcripts
            && s.report
                .formats
                .iter()
                .all(|f| matches!(f.as_str(), "json" | "csv")),
        "invalid retention or report format",
    )?;
    require(
        !s.metrics.is_empty()
            && s.metrics
                .iter()
                .all(|m| matches!(m.as_str(), "caption_delivery_latency_ms" | "success_rate")),
        "invalid metrics",
    )?;
    require(
        s.run.repetitions > 0
            && s.run.timeout_ms > 0
            && s.run.inter_trial_ms > 0
            && s.run.inter_trial_ms <= s.run.timeout_ms,
        "invalid run settings",
    )?;
    let lines = read(child(&s.fixture.manifest)?, 4 << 20)?;
    let mut ids = HashSet::new();
    let mut remaining = 512 << 20;
    for line in std::str::from_utf8(&lines)
        .map_err(io::Error::other)?
        .lines()
    {
        let a: Audio = serde_json::from_str(line)?;
        require(
            valid_id(&a.id) && ids.insert(a.id) && !a.license.trim().is_empty(),
            "invalid or duplicate fixture ID or missing license",
        )?;
        let wav = read(child(&a.path)?, remaining.min(64 << 20))?;
        remaining -= wav.len() as u64;
        require(
            format!("{:x}", Sha256::digest(&wav)) == a.sha256,
            "WAV hash mismatch",
        )?;
        let reader = hound::WavReader::new(&wav[..]).map_err(io::Error::other)?;
        let spec = reader.spec();
        require(
            a.rate_hz == 48000
                && a.channels == 1
                && spec.sample_rate == 48000
                && spec.channels == 1
                && spec.bits_per_sample == 16
                && spec.sample_format == hound::SampleFormat::Int,
            "expected mono 48 kHz PCM16 WAV",
        )?;
        require(
            (1..=reader.duration()).contains(&a.end_frame_exclusive),
            "invalid speech boundary",
        )?;
        for sample in reader.into_samples::<i16>() {
            sample.map_err(io::Error::other)?;
        }
    }
    require(
        !ids.is_empty() && ids.len() * usize::from(s.run.repetitions) <= 100_000,
        "invalid trial count",
    )?;
    Ok((s, ids.len()))
}

pub fn run(path: &Path, target: &str) -> crate::Outcome {
    let (s, n) = validate(path).map_err(|e| (2, e.to_string()))?;
    let socket = UdpSocket::bind(("127.0.0.1", s.output.port))
        .map_err(|e| (4, format!("OSC bind failed: {e}")))?;
    let graph = crate::monitor::doctor(Some(target))?;
    Ok(
        json!({"scenario":s.id,"fixtures":n,"planned":n*usize::from(s.run.repetitions),
        "warmups":s.run.warmup_samples,"seed":s.run.seed,"port":socket.local_addr().ok(),
        "target":graph["nodes"],"isolation_verified":false,"calibrated":false}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proposal_and_rejections() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dir = root.join("fixtures");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("sample.wav");
        let mut writer = hound::WavWriter::create(
            &file,
            hound::WavSpec {
                channels: 1,
                sample_rate: 48000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        writer.write_sample(1i16).unwrap();
        writer.finalize().unwrap();
        let hash = format!("{:x}", Sha256::digest(std::fs::read(&file).unwrap()));
        let mut row = json!({"id":"test","path":"fixtures/sample.wav","sha256":hash,"rate_hz":48000,"channels":1,"end_frame_exclusive":1,"license":"CC0"});
        let manifest = dir.join("ja-speech.jsonl");
        let path = root.join("test.yaml");
        let yaml = include_str!("../../docs/naberius-proposal.md")
            .split_once("```yaml\n")
            .unwrap()
            .1
            .split_once("```")
            .unwrap()
            .0;
        std::fs::write(&path, yaml).unwrap();
        std::fs::write(&manifest, row.to_string()).unwrap();
        assert_eq!(validate(&path).unwrap().1, 1);
        for invalid in [
            yaml.replace("false", "true"),
            format!("{yaml}\ncommand: echo\n"),
            format!("{yaml}\nschema_version: 1\n"),
            format!("{yaml}\n---\ncommand: echo\n"),
            yaml.replace("127.0.0.1", "0.0.0.0"),
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(validate(&path).is_err());
        }
        std::fs::write(&path, yaml).unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::copy(&file, outside.path().join("sample.wav")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("escape")).unwrap();
        for (key, bad) in [
            ("sha256", json!("bad")),
            ("end_frame_exclusive", json!(2)),
            ("path", json!("escape/sample.wav")),
        ] {
            let old = row[key].take();
            row[key] = bad;
            std::fs::write(&manifest, row.to_string()).unwrap();
            assert!(validate(&path).is_err());
            row[key] = old;
        }
    }
}
