mod glyph;
mod ipc;

use std::cell::{Cell, RefCell};
use std::error::Error;
use std::rc::Rc;
use webrender_api::units::DevicePoint;
use winit::event::{ElementState, MouseButton as WButton, MouseScrollDelta};
use winit::window::Window;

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
use winit::keyboard::{Key, NamedKey};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::WindowId;

struct AppState {
    window: Window,
    servo: Servo,
    rendering_context: Rc<WindowRenderingContext>,
    webviews: RefCell<Vec<WebView>>,
    cursor: Cell<DevicePoint>,
    net: Rc<NetClient>,
    address_bar_text: RefCell<String>,
    focused: Cell<bool>,
    selected: Cell<bool>,
    overlay: glyph::Overlay,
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
        let overlay = glyph::Overlay::new(rendering_context.glow_gl_api());

        let net = Rc::new(
            NetClient::spawn(Box::new(waker.clone())).expect("failed to start network-stack IPC"),
        );

        let servo = ServoBuilder::default()
            .event_loop_waker(Box::new(waker.clone()))
            .build();
        servo.set_delegate(Rc::new(BrowserServoDelegate(net.clone())));
        servo.setup_logging();

        let url = std::env::args()
            .nth(1)
            .unwrap_or_else(|| "https://www.wikipedia.org".into());

        let state = Rc::new(AppState {
            window,
            servo,
            rendering_context,
            webviews: Default::default(),
            cursor: Cell::new(DevicePoint::default()),
            net,
            address_bar_text: RefCell::new(url.clone()),
            focused: Cell::new(false),
            selected: Cell::new(false),
            overlay,
        });

        let webview = WebViewBuilder::new(&state.servo, state.rendering_context.clone())
            .url(Url::parse(&url).expect("invalid url"))
            .hidpi_scale_factor(Scale::new(state.window.scale_factor() as f32))
            .delegate(state.clone())
            .build();

        state.webviews.borrow_mut().push(webview);
        *self = Self::Running(state);
    }

    fn user_event(&mut self, _: &ActiveEventLoop, _: WakerEvent) {
        if let Self::Running(s) = self {
            s.net.process_completed();
            s.servo.spin_event_loop();
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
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
            WindowEvent::Resized(size) => {
                webview.resize(size);
                s.window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                webview.paint();
                s.rendering_context.prepare_for_rendering();
                let size = s.window.inner_size();
                s.overlay.draw(
                    size.width as i32,
                    size.height as i32,
                    &s.address_bar_text.borrow(),
                    s.focused.get(),
                    s.selected.get(),
                );
                s.rendering_context.present();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = DevicePoint::new(position.x as f32, position.y as f32);
                s.cursor.set(p);
                webview.notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(p.into())));
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;
                if s.cursor.get().y < glyph::BAR_H as f32 {
                    if pressed {
                        s.selected.set(!s.focused.replace(true));
                        s.window.request_redraw();
                    }
                    return;
                }
                if pressed && s.focused.replace(false) {
                    s.selected.set(false);
                    s.window.request_redraw();
                }

                let action = if pressed {
                    MouseButtonAction::Down
                } else {
                    MouseButtonAction::Up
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
                if event.state != ElementState::Pressed || !s.focused.get() {
                    return;
                }
                match &event.logical_key {
                    Key::Named(NamedKey::Enter) => {
                        let t = s.address_bar_text.borrow().trim().to_string();
                        if let Ok(u) =
                            Url::parse(&t).or_else(|_| Url::parse(&format!("https://{t}")))
                        {
                            webview.load(u);
                        }
                        s.focused.set(false);
                        s.selected.set(false);
                    }
                    Key::Named(NamedKey::Backspace) => {
                        let mut t = s.address_bar_text.borrow_mut();
                        if s.selected.replace(false) {
                            t.clear();
                        } else {
                            t.pop();
                        }
                    }
                    Key::Named(NamedKey::Escape) => {
                        s.focused.set(false);
                        s.selected.set(false);
                    }
                    _ => {
                        if let Some(t) = &event.text {
                            let mut a = s.address_bar_text.borrow_mut();
                            if s.selected.replace(false) {
                                a.clear();
                            }
                            a.extend(t.chars().filter(|c| c.is_ascii() && !c.is_control()));
                        }
                    }
                }
                s.window.request_redraw();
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
