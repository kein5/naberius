use crossbeam_queue::ArrayQueue;
use pipewire as pw;
use pw::{
    loop_::Timeout,
    properties::properties,
    spa,
    stream::{StreamBox, StreamFlags},
};
use serde_json::{Value, json};
use std::{
    error::Error,
    fs,
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::UnixStream,
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
const Q: usize = 256;
const PAIRS: usize = 20;
const PERIOD: usize = 16;
const DELAY_NS: i64 = 20_000_000;

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn format() -> Result<Vec<u8>> {
    let mut audio = spa::param::audio::AudioInfoRaw::new();
    audio.set_format(spa::param::audio::AudioFormat::F32LE);
    audio.set_rate(48000);
    audio.set_channels(1);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    audio.set_position(position);
    let obj = spa::pod::Object {
        type_: spa::sys::SPA_TYPE_OBJECT_Format,
        id: spa::sys::SPA_PARAM_EnumFormat,
        properties: audio.into(),
    };
    Ok(spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|_| "format serialization")?
    .0
    .into_inner())
}

fn probe(stop: Arc<AtomicBool>) -> Result<Value> {
    let private = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let root = private.path();
    let conf = root.join("calibration.conf");
    fs::write(&conf, include_str!("calibration.conf"))?;
    let mut cmd = Command::new("pipewire");
    let parent = rustix::process::getpid();
    // SAFETY: the child only issues prctl and getppid before exec. No allocation or locks.
    unsafe {
        cmd.pre_exec(move || {
            rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::TERM))?;
            if rustix::process::getppid() != Some(parent) {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            Ok(())
        });
    }
    let _server = Server(
        cmd.env("PIPEWIRE_RUNTIME_DIR", root)
            .env_remove("PIPEWIRE_CONFIG_NAME")
            .arg("-c")
            .arg(conf)
            .spawn()?,
    );
    let socket = root.join("naberius");
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let fd = UnixStream::connect(socket)?;
    pw::init();
    let main = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main, None)?;
    let core = context.connect_fd_rc(fd.into(), None)?;
    let create = |name: &str, class: &str| {
        StreamBox::new(
            &core,
            name,
            properties! {
                "node.name"=>name,"media.type"=>"Audio","media.class"=>class,
                "node.autoconnect"=>"false","object.linger"=>"false","audio.channels"=>"1",
                "audio.position"=>"[ MONO ]","node.latency"=>"256/48000",
                "adapter.auto-port-config"=>"{ mode=dsp position=preserve }",
                "naberius.session"=>std::process::id().to_string()
            },
        )
    };
    let src = create("nab-source", "Audio/Source")?;
    let sink = create("nab-receiver", "Stream/Input/Audio")?;
    let format = format()?;
    let pod = spa::pod::Pod::from_bytes(&format).ok_or("invalid pod")?;
    let flags = StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
    let faults = Arc::new(AtomicBool::new(false));
    let sent = Arc::new(ArrayQueue::new(128));
    let received = Arc::new(ArrayQueue::new(128));
    let tx = sent.clone();
    let bad = faults.clone();
    let mut pulse = [0u8; Q * 4];
    pulse[..4].copy_from_slice(&0.25f32.to_le_bytes());
    let silence = [0u8; Q * 4];
    let _source = src
        .add_local_listener_with_user_data(0usize)
        .process(move |stream, index| {
            let Some(mut buf) = stream.dequeue_buffer() else {
                bad.store(true, Relaxed);
                return;
            };
            let requested = buf.requested() as usize;
            let Some(data) = buf.datas_mut().first_mut() else {
                bad.store(true, Relaxed);
                return;
            };
            let Some(bytes) = data.data() else {
                bad.store(true, Relaxed);
                return;
            };
            if requested != Q || bytes.len() < Q * 4 {
                bytes.fill(0);
                *data.chunk_mut().size_mut() = 0;
                bad.store(true, Relaxed);
                return;
            }
            *index += 1;
            let fire = index.is_multiple_of(PERIOD);
            bytes[..Q * 4].copy_from_slice(if fire { &pulse } else { &silence });
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.size_mut() = (Q * 4) as u32;
            *chunk.stride_mut() = 4;
            if fire
                && let Ok(t) = stream.time()
                && tx
                    .push((t.ticks(), t.now(), t.queued(), t.buffered(), t.delay()))
                    .is_err()
            {
                bad.store(true, Relaxed);
            }
        })
        .register()?;
    let rx = received.clone();
    let bad = faults.clone();
    let _sink = sink
        .add_local_listener_with_user_data(())
        .process(move |stream, _| {
            let Some(mut buf) = stream.dequeue_buffer() else {
                bad.store(true, Relaxed);
                return;
            };
            let Some(data) = buf.datas_mut().first_mut() else {
                bad.store(true, Relaxed);
                return;
            };
            let offset = data.chunk().offset() as usize;
            let size = data.chunk().size() as usize;
            let Some(bytes) = data.data().and_then(|b| b.get(offset..offset + size)) else {
                bad.store(true, Relaxed);
                return;
            };
            if size != Q * 4 {
                bad.store(true, Relaxed);
            }
            if bytes.starts_with(&0.25f32.to_le_bytes())
                && let Ok(t) = stream.time()
                && rx.push((t.ticks(), t.now(), Instant::now())).is_err()
            {
                bad.store(true, Relaxed);
            }
        })
        .register()?;
    src.connect(spa::utils::Direction::Output, None, flags, &mut [pod])?;
    sink.connect(spa::utils::Direction::Input, None, flags, &mut [pod])?;
    let tick = || {
        main.loop_()
            .iterate(Timeout::Finite(Duration::from_millis(5)))
    };
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(250) {
        tick();
    }
    let mut link = Command::new("pw-link")
        .env("PIPEWIRE_RUNTIME_DIR", root)
        .env("PIPEWIRE_REMOTE", "naberius")
        .args(["nab-source:capture_MONO", "nab-receiver:input_MONO"])
        .spawn()?;
    let mut observations = vec![];
    while start.elapsed() < Duration::from_secs(7)
        && observations.len() < PAIRS * 2
        && !stop.load(Relaxed)
    {
        tick();
        if let Some(status) = link.try_wait()?
            && !status.success()
        {
            return Err("mock link unavailable".into());
        }
        if let Some((ticks, now, instant)) = received.pop() {
            let Some((out_ticks, out_now, queued, buffered, delay)) = sent.pop() else {
                return Err("unpaired marker".into());
            };
            if observations.len() % 2 == 1 {
                thread::sleep(Duration::from_nanos(DELAY_NS as u64));
            }
            observations.push((
                out_ticks,
                ticks,
                now - out_now + instant.elapsed().as_nanos() as i64,
                queued,
                buffered,
                delay,
            ));
        }
    }
    let _ = link.kill();
    let _ = link.wait();
    let pairs: Vec<_> = observations
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| (p[0].2, p[1].2))
        .collect();
    let error = naberius::metrics::incremental_error_ns(&pairs, DELAY_NS);
    let stable = observations.len() >= 2
        && observations.windows(2).all(|w| {
            w[1].0.checked_sub(w[0].0) == Some((Q * PERIOD) as u64)
                && w[1].1.checked_sub(w[0].1) == Some((Q * PERIOD) as u64)
        });
    let ok = pairs.len() == PAIRS
        && stable
        && !faults.load(Relaxed)
        && error.p95.is_some_and(|e| e <= 2e9 * Q as f64 / 48000.);
    Ok(
        json!({"schema_version":1,"rate_hz":48000,"quantum_frames":Q,"delay_ns":DELAY_NS,
        "pairs":pairs.len(),"error_ns":error,"stable_ticks":stable,"stream_fault":faults.load(Relaxed),
        "increment_verified":ok,"quality":"unknown","clock":"private_dummy_driver",
        "interrupted":stop.load(Relaxed),
        "reason":if ok{"output_frame_mapping_unverified"}else{"increment_unverified"}}),
    )
}

pub fn run(out: &Path) -> crate::Outcome {
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    ctrlc::set_handler(move || signal.store(true, Relaxed)).map_err(|e| (1, e.to_string()))?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(out)
        .map_err(|e| (1, e.to_string()))?;
    let value = probe(stop.clone()).map_err(|e| (4, e.to_string()))?;
    let file =
        fs::File::create_new(out.join("calibration.json")).map_err(|e| (1, e.to_string()))?;
    serde_json::to_writer(file, &value).map_err(|e| (1, e.to_string()))?;
    if stop.load(Relaxed) {
        return Err((130, "calibration interrupted".into()));
    }
    Ok(value)
}
