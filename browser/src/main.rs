mod ipc;

use std::cell::{Cell, RefCell};
use std::error::Error;
use std::rc::Rc;
use webrender_api::units::DevicePoint;
use winit::event::{ElementState, MouseButton as WButton, MouseScrollDelta};
use winit::window::Window;

pub mod ui {
    pub fn draw_rectangle(_x: f32, _y: f32, _width: f32, _height: f32, _color: &[f32; 4]) {}
}

use euclid::Scale;
use ipc::NetClient;
use servo::{
    EventLoopWaker, InputEvent, MouseButton, MouseButtonAction, MouseButtonEvent, MouseMoveEvent,
    RenderingContext, Servo, ServoBuilder, ServoDelegate, WebResourceLoad, WebView, WebViewBuilder,
    WebViewDelegate, WheelDelta, WheelEvent, WheelMode, WindowRenderingContext,
};
use url::Url;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::WindowId;

struct UIElement {
    id: u64,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    text: String,
}

struct AppState {
    window: Window,
    servo: Servo,
    rendering_context: Rc<WindowRenderingContext>,
    webviews: RefCell<Vec<WebView>>,
    cursor: Cell<DevicePoint>,
    net: Rc<NetClient>,
    current_url: RefCell<String>,
    back_enabled: Cell<bool>,
    forward_enabled: Cell<bool>,
    address_bar_text: RefCell<String>,
    toolbar_visible: Cell<bool>,
    ui_elements: RefCell<Vec<UIElement>>,
}

impl AppState {
    fn update_nav_buttons(&self) {
        self.back_enabled.set(false);
        self.forward_enabled.set(false);
        if let Some(_webview) = self.webviews.borrow().last() {}
    }

    fn create_toolbar(&self) {
        let width = self.window.inner_size().width as f32;
        let height = 40.0;
        let toolbar_y = 10.0;
        let back_width = 50.0;
        let forward_width = 50.0;

        let mut elements = self.ui_elements.borrow_mut();
        elements.clear();

        elements.push(UIElement {
            id: 1,
            x: 10.0,
            y: toolbar_y,
            width: back_width,
            height,
            text: "< Back".to_string(),
        });
        elements.push(UIElement {
            id: 2,
            x: back_width + 20.0,
            y: toolbar_y,
            width: forward_width,
            height,
            text: "Forward >".to_string(),
        });
        elements.push(UIElement {
            id: 3,
            x: back_width + forward_width + 30.0,
            y: toolbar_y,
            width: width - back_width - forward_width - 40.0,
            height,
            text: String::new(),
        });
        *self.address_bar_text.borrow_mut() = self.current_url.borrow().clone();
    }

    fn handle_click(&self, screen_x: f64, screen_y: f64) {
        if screen_y > 50.0 {
            return;
        }
        let elements = self.ui_elements.borrow();
        for element in &*elements {
            if screen_x >= element.x as f64
                && screen_x <= (element.x + element.width) as f64
                && screen_y >= element.y as f64
                && screen_y <= (element.y + element.height) as f64
            {
                self.handle_ui_click(element.id);
                return;
            }
        }
    }

    fn handle_ui_click(&self, id: u64) {
        match id {
            1 => {
                println!("[Browser UI] Back button clicked");
                if self.back_enabled.get() {
                    if let Err(e) = self.dummy_navigation("back") {
                        eprintln!("[Browser UI] Failed to navigate back: {}", e);
                    }
                }
            }
            2 => {
                println!("[Browser UI] Forward button clicked");
                if self.forward_enabled.get() {
                    if let Err(e) = self.dummy_navigation("forward") {
                        eprintln!("[Browser UI] Failed to navigate forward: {}", e);
                    }
                }
            }
            3 => println!("[Browser UI] Address bar focused"),
            _ => {}
        }
    }

    fn dummy_navigation(&self, direction: &str) -> Result<(), Box<dyn Error>> {
        eprintln!("[Browser UI] Navigating {}", direction);
        Ok(())
    }
}

impl WebViewDelegate for AppState {
    fn notify_new_frame_ready(&self, _: WebView) {
        self.window.request_redraw();
    }

    fn load_web_resource(&self, _webview: WebView, load: WebResourceLoad) {
        self.net.handle_load(load);
    }
}

struct BrowserServoDelegate(Rc<NetClient>);

impl ServoDelegate for BrowserServoDelegate {
    fn load_web_resource(&self, load: WebResourceLoad) {
        self.0.handle_load(load);
    }
}

enum App {
    Initial(Waker),
    Running(Rc<AppState>),
}

impl ApplicationHandler<WakerEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let Self::Initial(waker) = self else { return };
        let display_handle = event_loop.display_handle().expect("display handle");
        let window = event_loop
            .create_window(Window::default_attributes())
            .expect("window");
        let window_handle = window.window_handle().expect("window handle");
        let rendering_context = Rc::new(
            WindowRenderingContext::new(display_handle, window_handle, window.inner_size())
                .expect("rendering context"),
        );
        let _ = rendering_context.make_current();

        let net = Rc::new(
            NetClient::spawn(Box::new(waker.clone())).expect("failed to start network-stack IPC"),
        );

        let servo = ServoBuilder::default()
            .event_loop_waker(Box::new(waker.clone()))
            .build();
        servo.set_delegate(Rc::new(BrowserServoDelegate(net.clone())));
        servo.setup_logging();

        let current_url = std::env::args()
            .nth(1)
            .unwrap_or_else(|| "https://www.wikipedia.org".into());

        let state = Rc::new(AppState {
            window,
            servo,
            rendering_context,
            webviews: Default::default(),
            cursor: Cell::new(DevicePoint::default()),
            net,
            current_url: RefCell::new(current_url.clone()),
            back_enabled: Cell::new(false),
            forward_enabled: Cell::new(false),
            address_bar_text: RefCell::new(current_url.clone()),
            toolbar_visible: Cell::new(true),
            ui_elements: RefCell::new(Vec::new()),
        });

        let webview = WebViewBuilder::new(&state.servo, state.rendering_context.clone())
            .url(Url::parse(&current_url).expect("invalid url"))
            .hidpi_scale_factor(Scale::new(state.window.scale_factor() as f32))
            .delegate(state.clone())
            .build();

        state.webviews.borrow_mut().push(webview);
        state.create_toolbar();
        *self = Self::Running(state);
    }

    fn user_event(&mut self, _: &ActiveEventLoop, _: WakerEvent) {
        if let Self::Running(s) = self {
            s.net.process_completed();
            s.servo.spin_event_loop();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Self::Running(s) = self else { return };

        if let WindowEvent::CloseRequested = event {
            unsafe { libc::_exit(0) }
        }

        s.servo.spin_event_loop();

        let webviews = s.webviews.borrow();
        let Some(webview) = webviews.last() else {
            return;
        };

        match event {
            WindowEvent::RedrawRequested => {
                webview.paint();
                s.rendering_context.present();
            }
            
            WindowEvent::Resized(size) => {
                webview.resize(size);
                s.window.request_redraw();
                s.create_toolbar();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = DevicePoint::new(position.x as f32, position.y as f32);
                s.cursor.set(p);
                webview.notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(p.into())));
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if state == ElementState::Pressed {
                    let p = s.cursor.get();
                    if p.y < 50.0 {
                        s.handle_click(p.x as f64, p.y as f64);
                        return;
                    }
                }

                let action = match state {
                    ElementState::Pressed => MouseButtonAction::Down,
                    ElementState::Released => MouseButtonAction::Up,
                };
                let button = match button {
                    WButton::Left => MouseButton::Primary,
                    WButton::Right => MouseButton::Secondary,
                    WButton::Middle => MouseButton::Auxiliary,
                    _ => return,
                };
                webview.notify_input_event(InputEvent::MouseButton(MouseButtonEvent::new(
                    action,
                    button,
                    s.cursor.get().into(),
                )));
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (x, y, mode) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => {
                        ((x * 76.0) as f64, (y * 76.0) as f64, WheelMode::DeltaLine)
                    }
                    MouseScrollDelta::PixelDelta(d) => (d.x, d.y, WheelMode::DeltaPixel),
                };
                webview.notify_input_event(InputEvent::Wheel(WheelEvent::new(
                    WheelDelta { x, y, z: 0.0, mode },
                    s.cursor.get().into(),
                )));
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed
                    && event.physical_key == PhysicalKey::Code(KeyCode::Enter)
                {
                    let url = s.address_bar_text.borrow().clone();
                    match Url::parse(&url) {
                        Ok(_) => eprintln!("[Browser UI] Navigation not yet implemented - URL: {}", url),
                        Err(e) => eprintln!("[Browser UI] Invalid URL: {}", e),
                    }
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone)]
struct Waker(EventLoopProxy<WakerEvent>);

#[derive(Debug)]
struct WakerEvent;

impl EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }
    fn wake(&self) {
        let _ = self.0.send_event(WakerEvent);
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("crypto provider");
    let event_loop = EventLoop::with_user_event().build()?;
    let mut app = App::Initial(Waker(event_loop.create_proxy()));
    event_loop.run_app(&mut app)?;
    Ok(())
}