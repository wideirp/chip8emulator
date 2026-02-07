use rand::{self, Rng};
use sdl2::render::Canvas;
use sdl2::{self, event::Event, keyboard::Keycode, pixels::Color, rect::Rect};
use std::env;
use std::fs::File;
use std::io::{self, Read};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::sleep;
use std::time::{Duration, Instant};

const INSTRUCTIONS_PER_SECOND: u16 = 700;
const MEM_SIZE: usize = 4096;
const SCREEN_HEIGHT: usize = 32;
const SCREEN_WIDTH: usize = 64;
const SCREEN_SIZE: usize = SCREEN_HEIGHT * SCREEN_WIDTH;
const PC_START: usize = 0x200;

const FONT: [u8; 80] = [
    0xF0, 0x90, 0x90, 0x90, 0xF0, // 0
    0x20, 0x60, 0x20, 0x20, 0x70, // 1
    0xF0, 0x10, 0xF0, 0x80, 0xF0, // 2
    0xF0, 0x10, 0xF0, 0x10, 0xF0, // 3
    0x90, 0x90, 0xF0, 0x10, 0x10, // 4
    0xF0, 0x80, 0xF0, 0x10, 0xF0, // 5
    0xF0, 0x80, 0xF0, 0x90, 0xF0, // 6
    0xF0, 0x10, 0x20, 0x40, 0x40, // 7
    0xF0, 0x90, 0xF0, 0x90, 0xF0, // 8
    0xF0, 0x90, 0xF0, 0x10, 0xF0, // 9
    0xF0, 0x90, 0xF0, 0x90, 0x90, // A
    0xE0, 0x90, 0xE0, 0x90, 0xE0, // B
    0xF0, 0x80, 0x80, 0x80, 0xF0, // C
    0xE0, 0x90, 0x90, 0x90, 0xE0, // D
    0xF0, 0x80, 0xF0, 0x80, 0xF0, // E
    0xF0, 0x80, 0xF0, 0x80, 0x80, // F
];

struct Beep {
    phase: f32,
    enable: Arc<AtomicBool>,
}

impl sdl2::audio::AudioCallback for Beep {
    type Channel = f32;

    fn callback(&mut self, out: &mut [f32]) {
        let on = self.enable.load(Ordering::Relaxed);

        if !on {
            for x in out.iter_mut() {
                *x = 0.0;
            }
            return;
        }

        let freq = 440.0;
        let sample_rate = 44100.0;
        let step = freq / sample_rate;

        for x in out.iter_mut() {
            *x = if self.phase < 0.5 { 0.25 } else { -0.25 };
            self.phase = (self.phase + step) % 1.0;
        }
    }
}

struct Chip8 {
    memory: [u8; MEM_SIZE],
    display: [bool; SCREEN_SIZE],
    pc: usize,
    i: u16,
    v: [u8; 16],
    stack: Vec<u16>,
    rng: rand::rngs::ThreadRng,
    delay_timer: u8,
    sound_timer: u8,
    keypad: [bool; 16],
    beep_on: Arc<AtomicBool>,
}

impl Chip8 {
    fn new() -> Self {
        Self {
            memory: [0; MEM_SIZE],
            display: [false; SCREEN_SIZE],
            pc: PC_START,
            i: 0,
            v: [0; 16],
            stack: Vec::new(),
            rng: rand::rng(),
            delay_timer: 0,
            sound_timer: 0,
            keypad: [false; 16],
            beep_on: Arc::new(AtomicBool::new(false)),
        }
    }

    fn load_rom(&mut self, rom: &[u8]) {
        if rom.len() > MEM_SIZE - PC_START {
            panic!("ROM is too large!")
        }
        self.memory[PC_START..PC_START + rom.len()].copy_from_slice(rom);
    }

    fn load_font(&mut self) {
        self.memory[0x50..0x50 + FONT.len()].copy_from_slice(&FONT);
    }

    fn run(&mut self, instructions_per_second: u32) {
        let instr_dt = Duration::from_secs_f64(1.0 / instructions_per_second as f64);
        let timer_dt = Duration::from_secs_f64(1.0 / 60.0);

        let mut next_instr = Instant::now();
        let mut next_timer = Instant::now();

        let sdl = sdl2::init().unwrap();

        let audio = sdl.audio().unwrap();

        let desired = sdl2::audio::AudioSpecDesired {
            freq: Some(44100),
            channels: Some(1),
            samples: None,
        };

        let beep_flag = self.beep_on.clone();

        let device = audio
            .open_playback(None, &desired, move |_spec| Beep {
                phase: 0.0,
                enable: beep_flag,
            })
            .unwrap();

        device.resume();

        let video = sdl.video().unwrap();
        let window = video
            .window("CHIP-8", 64 * 20, 32 * 20)
            .position_centered()
            .build()
            .unwrap();

        let mut canvas = window.into_canvas().build().unwrap();
        let mut event_pump = sdl.event_pump().unwrap();

        'running: loop {
            // ---- input ----
            for event in event_pump.poll_iter() {
                match event {
                    Event::Quit { .. } => break 'running,

                    Event::KeyDown {
                        keycode: Some(k), ..
                    } => {
                        if let Some(idx) = self.map_key(k) {
                            self.keypad[idx] = true;
                        }
                    }

                    Event::KeyUp {
                        keycode: Some(k), ..
                    } => {
                        if let Some(idx) = self.map_key(k) {
                            self.keypad[idx] = false;
                        }
                    }

                    _ => {}
                }
            }

            let now = Instant::now();

            // ---- CPU ----
            if now >= next_instr {
                self.tick();
                next_instr += instr_dt;
            }

            // ---- timers ----
            if now >= next_timer {
                self.tick_timers();
                next_timer += timer_dt;
            }

            // ---- render ----
            self.draw_window(&mut canvas);

            sleep(Duration::from_millis(1));
        }
    }

    fn tick(&mut self) {
        // fetch
        let opcode = u16::from_be_bytes([self.memory[self.pc], self.memory[self.pc + 1]]);
        self.pc += 2;

        // decode
        let op = (opcode >> 12) as u8;
        let x = ((opcode >> 8) & 0xF) as u8;
        let y = ((opcode >> 4) & 0xF) as u8;
        let n = (opcode & 0xF) as u8;
        let nn = (opcode & 0xFF) as u8;
        let nnn = opcode & 0xFFF;

        match op {
            0x0 => {
                if opcode == 0x00E0 {
                    self.clear_screen();
                } else if opcode == 0x00EE {
                    let ret_addr = self.stack.pop();
                    match ret_addr {
                        Some(v) => self.pc = v as usize,
                        None => panic!("Stack error"),
                    }
                } else {
                    panic!("Unknown 0xxx opcode: {opcode:04X}");
                }
            }
            0x1 => self.pc = nnn as usize,
            0x2 => {
                self.stack.push(self.pc as u16);
                self.pc = nnn as usize;
            }
            0x3 => {
                let vx = self.v[x as usize];
                if vx == nn {
                    self.pc += 2;
                }
            }
            0x4 => {
                let vx = self.v[x as usize];
                if vx != nn {
                    self.pc += 2;
                }
            }
            0x5 => {
                let vx = self.v[x as usize];
                let vy = self.v[y as usize];
                if vx == vy {
                    self.pc += 2;
                }
            }
            0x6 => self.v[x as usize] = nn,
            0x7 => self.v[x as usize] = self.v[x as usize].wrapping_add(nn),
            0x8 => {
                let vx = self.v[x as usize];
                let vy = self.v[y as usize];

                match n {
                    0 => self.v[x as usize] = vy,
                    1 => self.v[x as usize] = vx | vy,
                    2 => self.v[x as usize] = vx & vy,
                    3 => self.v[x as usize] = vx ^ vy,
                    4 => {
                        let (result, carry) = vx.overflowing_add(vy);
                        self.v[x as usize] = result;
                        self.v[0xF] = carry as u8
                    }
                    5 => {
                        let (result, carry) = vx.overflowing_sub(vy);
                        self.v[x as usize] = result;
                        self.v[0xF] = carry as u8
                    }
                    6 => {
                        // TODO: Make vx=vy optional
                        self.v[x as usize] = self.v[y as usize];
                        self.v[0xF] = self.v[x as usize] & 0x01;
                        self.v[x as usize] >>= 1;
                    }
                    7 => {
                        let (result, carry) = vy.overflowing_sub(vx);
                        self.v[x as usize] = result;
                        self.v[0xF] = carry as u8
                    }
                    0xE => {
                        // TODO: Make vx=vy optional
                        self.v[x as usize] = self.v[y as usize];
                        self.v[0xF] = (self.v[x as usize] & 0x80) >> 7;
                        self.v[x as usize] <<= 1;
                    }
                    _ => panic!("Unknown 8xxx opcode: {opcode:04X}"),
                }
            }
            0x9 => {
                let vx = self.v[x as usize];
                let vy = self.v[y as usize];
                if vx != vy {
                    self.pc += 2;
                }
            }
            0xA => self.i = nnn,
            0xB => {
                // TODO: Add super-chip quirk
                // https://tobiasvl.github.io/blog/write-a-chip-8-emulator/#bnnn-jump-with-offset
                self.pc = (nnn + self.v[0] as u16) as usize;
            }
            0xC => {
                let rn = self.rng.random_range(0..0x100) as u8 & nn;
                self.v[x as usize] = rn;
            }
            0xD => self.draw_sprite(x as usize, y as usize, n as usize),
            0xE => {
                let key = self.v[x as usize] as usize & 0xF;

                match nn {
                    0x9E => {
                        if self.keypad[key] {
                            self.pc += 2;
                        }
                    }
                    0xA1 => {
                        if !self.keypad[key] {
                            self.pc += 2;
                        }
                    }
                    _ => panic!("Unknown Exxx opcode: {opcode:04X}"),
                }
            }
            0xF => {
                match nn {
                    0x07 => {
                        self.v[x as usize] = self.delay_timer;
                    }

                    0x15 => {
                        self.delay_timer = self.v[x as usize];
                    }

                    0x18 => {
                        self.sound_timer = self.v[x as usize];
                    }

                    0x1E => {
                        let (result, carry) = self.i.overflowing_add(self.v[x as usize] as u16);
                        self.i = result;
                        self.v[0xF] = carry as u8;
                    }

                    0x29 => {
                        self.i = 0x50 + (5 * self.v[x as usize]) as u16;
                    }

                    0x0A => {
                        // wait for key
                        if let Some((i, _)) = self
                            .keypad
                            .iter()
                            .enumerate()
                            .find(|(_, pressed)| **pressed)
                        {
                            self.v[x as usize] = i as u8;
                        } else {
                            // repeat this instruction
                            self.pc -= 2;
                        }
                    }

                    0x55 => {
                        for idx in 0..=x as usize {
                            // TODO: Add option to increment I for older game support
                            let mem_loc = self.i as usize + idx;
                            self.memory[mem_loc] = self.v[idx];
                        }
                    }

                    0x65 => {
                        for idx in 0..=x as usize {
                            let mem_loc = self.i as usize + idx;
                            self.v[idx] = self.memory[mem_loc];
                        }
                    }

                    0x33 => {
                        let vx = self.v[x as usize];
                        self.memory[self.i as usize] = vx / 100;
                        self.memory[self.i as usize + 1] = (vx % 100) / 10;
                        self.memory[self.i as usize + 2] = vx % 10;
                    }

                    _ => panic!("Unknown Fx opcode: {opcode:04X}"),
                }
            }
            _ => panic!("Unknown opcode: {opcode:04X}"),
        }
    }

    fn clear_screen(&mut self) {
        self.display.fill(false);
    }

    fn draw_sprite(&mut self, vx: usize, vy: usize, height: usize) {
        let x = self.v[vx];
        let y = self.v[vy];
        self.v[0xF] = 0;

        eprintln!("Drawing sprite at ({}, {}) height {}", x, y, height);
        eprintln!("I = 0x{:03X}", self.i);

        for row in 0..height {
            let sprite_byte = self.memory[(self.i as usize + row) as usize];
            eprintln!("Row {}: byte 0x{:02X}", row, sprite_byte);

            for col in 0..8 as usize {
                let pixel = ((sprite_byte >> (7 - col)) & 1) == 1;
                if !pixel {
                    continue;
                }

                let screen_x = (x as usize + col) % SCREEN_WIDTH;
                let screen_y = (y as usize + row) % SCREEN_HEIGHT;
                let idx = screen_y * SCREEN_WIDTH + screen_x;

                eprintln!("Flipping pixel at ({}, {})", screen_x, screen_y);

                if self.display[idx] {
                    self.v[0xF] = 1;
                }
                self.display[idx] = !self.display[idx];
            }
        }
        eprintln!("VF after draw: {}", self.v[0xF]);
    }

    fn draw_window(&self, canvas: &mut Canvas<sdl2::video::Window>) {
        let scale = 20;

        canvas.set_draw_color(Color::BLACK);
        canvas.clear();

        canvas.set_draw_color(Color::WHITE);

        for y in 0..SCREEN_HEIGHT {
            for x in 0..SCREEN_WIDTH {
                if self.display[y * SCREEN_WIDTH + x] {
                    let _ = canvas.fill_rect(Rect::new(
                        (x * scale) as i32,
                        (y * scale) as i32,
                        scale as u32,
                        scale as u32,
                    ));
                }
            }
        }

        canvas.present();
    }

    fn tick_timers(&mut self) {
        if self.delay_timer > 0 {
            self.delay_timer -= 1;
        }

        if self.sound_timer > 0 {
            self.sound_timer -= 1;
            self.beep_on.store(true, Ordering::Relaxed);
        } else {
            self.beep_on.store(false, Ordering::Relaxed);
        }
    }

    fn map_key(&mut self, key: Keycode) -> Option<usize> {
        match key {
            Keycode::Num1 => Some(0x1),
            Keycode::Num2 => Some(0x2),
            Keycode::Num3 => Some(0x3),
            Keycode::Num4 => Some(0xC),

            Keycode::Q => Some(0x4),
            Keycode::W => Some(0x5),
            Keycode::E => Some(0x6),
            Keycode::R => Some(0xD),

            Keycode::A => Some(0x7),
            Keycode::S => Some(0x8),
            Keycode::D => Some(0x9),
            Keycode::F => Some(0xE),

            Keycode::Z => Some(0xA),
            Keycode::X => Some(0x0),
            Keycode::C => Some(0xB),
            Keycode::V => Some(0xF),

            _ => None,
        }
    }
}

fn main() -> io::Result<()> {
    let path = env::args().nth(1).expect("usage: chip8emulator <file>");

    let mut chip = Chip8::new();
    chip.load_font();

    // open and read rom into memory
    let mut file = File::open(path)?;
    let mut rom = Vec::new();
    file.read_to_end(&mut rom)?;
    chip.load_rom(&rom);

    // fetch, decode and execute
    chip.run(INSTRUCTIONS_PER_SECOND as u32);

    Ok(())
}
