//! An openDAQ module written in Rust, with one function block and one device.
//!
//! * `RustGain` multiplies its input signal by its gain, which can be set as
//!   a factor (`Gain`) or in decibels (`GainDb`); each property's handler
//!   keeps the other in step.
//! * `RustDemoDevice`, reached at `daq.rustdemo://device0`, has two channels,
//!   `Sine` and `Square`, that generate waveforms in real time.  Each channel
//!   has `Frequency` and `Amplitude` properties and refuses a frequency at or
//!   above half the sample rate; the device's `SampleRate` applies to both.
//!
//! Build it with `cargo build -p opendaq-module --example demo_module`, then
//! copy the library to a module folder under a `*.module.<ext>` name; the
//! `demo_module_host` example of the `opendaq` crate does that and drives
//! both types.

use std::f64::consts::TAU;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use opendaq_module::opendaq::{
    DataDescriptor, DataDescriptorBuilder, DataPacket, DataRule, InputPort, Property,
    PropertyBuilder, Range, Ratio, SampleType, SignalConfig, Unit,
};
use opendaq_module::{
    ChannelHandle, ChannelSetup, Ctx, DeviceImpl, DeviceSetup, DiscoveredDevice, FunctionBlockImpl,
    FunctionBlockSetup, Result,
};

fn differs(a: f64, b: f64) -> bool {
    (a - b).abs() > 1e-9 * a.abs().max(b.abs()).max(1.0)
}

pub struct Gain {
    gain: f64,
    decibels: f64,
    output: SignalConfig,
    output_domain: SignalConfig,
    value_descriptor: Option<DataDescriptor>,
}

impl FunctionBlockImpl for Gain {
    const ID: &'static str = "RustGain";
    const NAME: &'static str = "Gain (Rust)";
    const DESCRIPTION: &'static str = "Multiplies the input signal by a constant";

    fn new(setup: &mut FunctionBlockSetup<Self>) -> Result<Self> {
        setup.add_property(&Property::float("Gain", 1.0, true)?)?;
        setup.add_property(&Property::float("GainDb", 0.0, true)?)?;
        // Writing the other property runs its handler before the write
        // returns; the comparison ends the exchange once both agree.
        setup.on_property_value_write("Gain", |fb, args| {
            fb.gain = args.value()?.try_into()?;
            if fb.gain != 0.0 {
                let decibels = 20.0 * fb.gain.abs().log10();
                if differs(decibels, fb.decibels) {
                    fb.decibels = decibels;
                    fb.set_property("GainDb", decibels)?;
                }
            }
            Ok(())
        })?;
        setup.on_property_value_write("GainDb", |fb, args| {
            fb.decibels = args.value()?.try_into()?;
            let gain = fb.gain.signum() * 10f64.powf(fb.decibels / 20.0);
            if differs(gain, fb.gain) {
                fb.gain = gain;
                fb.set_property("Gain", gain)?;
            }
            Ok(())
        })?;

        setup.add_input_port("Input")?;
        let output = setup.add_signal("Output")?;
        let output_domain = setup.add_signal("OutputDomain")?;
        output.set_domain_signal(&output_domain)?;
        Ok(Gain {
            gain: 1.0,
            decibels: 0.0,
            output,
            output_domain,
            value_descriptor: None,
        })
    }

    fn on_input_descriptors(
        fb: &mut Ctx<Self>,
        _port: &InputPort,
        value: Option<DataDescriptor>,
        domain: Option<DataDescriptor>,
    ) -> Result<()> {
        if let Some(domain) = domain {
            fb.output_domain.set_descriptor(&domain)?;
        }
        if let Some(input) = value {
            let builder = DataDescriptorBuilder::new()?;
            builder.set_sample_type(SampleType::Float64)?;
            builder.set_name(&format!("{} x gain", input.name()?))?;
            if let Some(unit) = input.unit()? {
                builder.set_unit(&unit)?;
            }
            let descriptor = builder
                .build()?
                .ok_or("the descriptor builder returned nothing")?;
            fb.output.set_descriptor(&descriptor)?;
            fb.value_descriptor = Some(descriptor);
        }
        Ok(())
    }

    fn on_data(fb: &mut Ctx<Self>, _port: &InputPort, packet: &DataPacket) -> Result<()> {
        let Some(value_descriptor) = &fb.value_descriptor else {
            return Ok(());
        };
        // The output shares the input's domain packet, so its timestamps stay
        // exact whatever rule the input's domain follows.
        let domain = packet
            .domain_packet()?
            .ok_or("the input packet has no domain")?;
        let mut samples = packet.data::<f64>()?;
        for sample in &mut samples {
            *sample *= fb.gain;
        }
        let out = DataPacket::with_domain(&domain, value_descriptor, samples.len(), 0)?;
        out.set_data(&samples)?;

        fb.output.send_packet(&out)?;
        fb.output_domain.send_packet(&domain)?;
        Ok(())
    }
}

const SAMPLE_RATES: [u32; 4] = [100, 500, 1000, 2000];
const DEFAULT_RATE_INDEX: usize = 2;
const TICKS_PER_SECOND: i64 = 1_000_000;
const MAX_AMPLITUDE: f64 = 10.0;

#[derive(Clone, Copy)]
enum Waveform {
    Sine,
    Square,
}

impl Waveform {
    /// The name of the channel and of its signal.
    fn name(self) -> &'static str {
        match self {
            Waveform::Sine => "Sine",
            Waveform::Square => "Square",
        }
    }
}

/// The state of one channel of the demo device.
struct Generator {
    waveform: Waveform,
    rate: u32,
    frequency: f64,
    amplitude: f64,
    phase: f64,
    value: SignalConfig,
    time: SignalConfig,
    value_descriptor: DataDescriptor,
    time_descriptor: DataDescriptor,
}

impl Generator {
    fn new(channel: &mut ChannelSetup<Self>, waveform: Waveform, rate: u32) -> Result<Self> {
        let name = waveform.name();
        channel.add_property(&bounded_float("Frequency", 5.0, 0.1, 500.0, &hertz()?)?)?;
        channel.on_property_value_write("Frequency", |generator, args| {
            let frequency: f64 = args.value()?.try_into()?;
            let limit = f64::from(generator.rate) / 2.0;
            if frequency >= limit {
                return Err(
                    format!("Frequency must stay below {limit} Hz, half the sample rate").into(),
                );
            }
            generator.frequency = frequency;
            Ok(())
        })?;
        channel.add_property(&bounded_float(
            "Amplitude",
            1.0,
            0.0,
            MAX_AMPLITUDE,
            &volt()?,
        )?)?;
        channel.on_property_value_write("Amplitude", |generator, args| {
            generator.amplitude = args.value()?.try_into()?;
            Ok(())
        })?;

        let value = channel.add_signal(name)?;
        let time = channel.add_signal(&format!("{name}Time"))?;
        let builder = DataDescriptorBuilder::new()?;
        builder.set_sample_type(SampleType::Float64)?;
        builder.set_name(name)?;
        builder.set_unit(&volt()?)?;
        builder.set_value_range(&Range::new(-MAX_AMPLITUDE, MAX_AMPLITUDE)?)?;
        let value_descriptor = builder
            .build()?
            .ok_or("the descriptor builder returned nothing")?;
        value.set_descriptor(&value_descriptor)?;
        let time_descriptor = time_descriptor(rate)?;
        time.set_descriptor(&time_descriptor)?;
        value.set_domain_signal(&time)?;

        Ok(Generator {
            waveform,
            rate,
            frequency: 5.0,
            amplitude: 1.0,
            phase: 0.0,
            value,
            time,
            value_descriptor,
            time_descriptor,
        })
    }

    /// Switches to a new sample rate, lowering the frequency when it would
    /// no longer stay below half the rate.
    fn set_rate(generator: &mut Ctx<Self>, rate: u32) -> Result<()> {
        generator.rate = rate;
        generator.time_descriptor = time_descriptor(rate)?;
        generator.time.set_descriptor(&generator.time_descriptor)?;
        let limit = f64::from(rate) / 2.0;
        if generator.frequency >= limit {
            generator.set_property("Frequency", limit / 2.0)?;
        }
        Ok(())
    }

    fn send(&mut self, count: usize, offset: i64) -> Result<()> {
        let step = TAU * self.frequency / f64::from(self.rate);
        let samples: Vec<f64> = (0..count)
            .map(|_| {
                let level = match self.waveform {
                    Waveform::Sine => self.phase.sin(),
                    Waveform::Square if self.phase < TAU / 2.0 => 1.0,
                    Waveform::Square => -1.0,
                };
                self.phase = (self.phase + step) % TAU;
                self.amplitude * level
            })
            .collect();
        let time = DataPacket::new(&self.time_descriptor, count, offset)?;
        let value = DataPacket::with_domain(&time, &self.value_descriptor, count, 0)?;
        value.set_data(&samples)?;
        self.value.send_packet(&value)?;
        self.time.send_packet(&time)?;
        Ok(())
    }
}

fn bounded_float(name: &str, default: f64, min: f64, max: f64, unit: &Unit) -> Result<Property> {
    let builder = PropertyBuilder::float(name, default)?;
    builder.set_min_value(min)?;
    builder.set_max_value(max)?;
    builder.set_unit(unit)?;
    Ok(builder
        .build()?
        .ok_or("the property builder returned nothing")?)
}

fn volt() -> Result<Unit> {
    Ok(Unit::new(-1, "V", "volt", "voltage")?)
}

fn hertz() -> Result<Unit> {
    Ok(Unit::new(-1, "Hz", "hertz", "frequency")?)
}

/// Microsecond ticks since the Unix epoch, one sample apart.
fn time_descriptor(rate: u32) -> Result<DataDescriptor> {
    let builder = DataDescriptorBuilder::new()?;
    builder.set_sample_type(SampleType::Int64)?;
    builder.set_name("Time")?;
    builder.set_unit(&Unit::new(-1, "s", "second", "time")?)?;
    builder.set_tick_resolution(Ratio::new(1, TICKS_PER_SECOND))?;
    builder.set_origin("1970-01-01T00:00:00Z")?;
    builder.set_rule(&DataRule::linear(TICKS_PER_SECOND / i64::from(rate), 0)?)?;
    Ok(builder
        .build()?
        .ok_or("the descriptor builder returned nothing")?)
}

fn ticks_since_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_micros() as i64)
}

pub struct DemoDevice {
    rate: u32,
    channels: Vec<ChannelHandle<Generator>>,
    started: Instant,
    start_ticks: i64,
    samples_sent: u64,
}

impl DemoDevice {
    fn restart(&mut self) {
        self.started = Instant::now();
        self.start_ticks = ticks_since_epoch();
        self.samples_sent = 0;
    }
}

impl DeviceImpl for DemoDevice {
    const ID: &'static str = "RustDemoDevice";
    const NAME: &'static str = "Rust demo device";
    const DESCRIPTION: &'static str = "Generates a sine and a square wave";
    const CONNECTION_PREFIX: &'static str = "daq.rustdemo";
    const ACQUISITION_PERIOD: Option<Duration> = Some(Duration::from_millis(20));

    fn discover() -> Vec<DiscoveredDevice> {
        vec![DiscoveredDevice {
            connection_string: "daq.rustdemo://device0".into(),
            name: "Rust demo device".into(),
            serial_number: "RUST-0001".into(),
        }]
    }

    fn new(setup: &mut DeviceSetup<Self>, _connection_string: &str) -> Result<Self> {
        setup.set_info("Rust demo device", "RUST-0001")?;
        let labels: Vec<String> = SAMPLE_RATES
            .iter()
            .map(|rate| format!("{rate} Hz"))
            .collect();
        setup.add_property(&Property::selection(
            "SampleRate",
            labels,
            DEFAULT_RATE_INDEX as i64,
            true,
        )?)?;
        setup.on_property_value_write("SampleRate", |device, args| {
            let index: i64 = args.value()?.try_into()?;
            let rate = *usize::try_from(index)
                .ok()
                .and_then(|index| SAMPLE_RATES.get(index))
                .ok_or("SampleRate is out of range")?;
            let previous = device.rate;
            for (switched, channel) in device.channels.iter().enumerate() {
                if let Err(e) = channel.lock(|generator| Generator::set_rate(generator, rate)) {
                    // Refusing the write must leave every channel at the old
                    // rate; the original failure is the one worth reporting.
                    for channel in &device.channels[..switched] {
                        let _ = channel.lock(|generator| Generator::set_rate(generator, previous));
                    }
                    return Err(e);
                }
            }
            device.rate = rate;
            device.restart();
            Ok(())
        })?;

        let rate = SAMPLE_RATES[DEFAULT_RATE_INDEX];
        let channels = [Waveform::Sine, Waveform::Square]
            .into_iter()
            .map(|waveform| {
                setup.add_channel(waveform.name(), |channel| {
                    Generator::new(channel, waveform, rate)
                })
            })
            .collect::<Result<_>>()?;
        Ok(DemoDevice {
            rate,
            channels,
            started: Instant::now(),
            start_ticks: ticks_since_epoch(),
            samples_sent: 0,
        })
    }

    fn acquire(device: &mut Ctx<Self>) -> Result<()> {
        let rate = u64::from(device.rate);
        let due = device.started.elapsed().as_micros() as u64 * rate / TICKS_PER_SECOND as u64;
        // After a stall, such as a suspended process, skip ahead rather than
        // send a burst of stale samples.
        if due > device.samples_sent + rate {
            device.restart();
            return Ok(());
        }
        let count = (due - device.samples_sent.min(due)) as usize;
        if count == 0 {
            return Ok(());
        }

        let delta = TICKS_PER_SECOND / i64::from(device.rate);
        let offset = device.start_ticks + device.samples_sent as i64 * delta;
        // One channel's failure must not stall the others, nor make them
        // resend this time range on the next run.
        let mut outcome = Ok(());
        for channel in &device.channels {
            let sent = channel.lock(|generator| generator.send(count, offset));
            outcome = outcome.and(sent);
        }
        device.samples_sent += count as u64;
        outcome
    }
}

opendaq_module::module!(
    id: "RustDemoModule",
    name: "Rust demo module",
    version: (0, 1, 0),
    function_blocks: [Gain],
    devices: [DemoDevice],
);
