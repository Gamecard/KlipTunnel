//! Selbst gezeichnete Symbole; unabhängig davon, welche Zeichen die Schriften enthalten.

use egui::{pos2, vec2, Color32, Painter, Pos2, Rect, Shape, Stroke};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Dashboard,
    Camera,
    Console,
    Files,
    Link,
    Up,
    Down,
    Left,
    Right,
    Play,
    Pause,
    Stop,
    Trash,
    Refresh,
    Backspace,
    Enter,
    Shift,
    Close,
    Plus,
    Minus,
    Check,
    Upload,
    Send,
}

pub fn paint(p: &Painter, icon: Icon, rect: Rect, color: Color32) {
    // Alle Koordinaten in einem 24er-Raster.
    let s = rect.width().min(rect.height()) / 24.0;
    let o = rect.center() - vec2(12.0, 12.0) * s;
    let at = |x: f32, y: f32| -> Pos2 { o + vec2(x, y) * s };
    let stroke = Stroke::new((2.0 * s).max(1.2), color);
    let line = |pts: &[(f32, f32)]| {
        p.add(Shape::line(pts.iter().map(|&(x, y)| at(x, y)).collect(), stroke));
    };
    let closed = |pts: &[(f32, f32)]| {
        p.add(Shape::closed_line(pts.iter().map(|&(x, y)| at(x, y)).collect(), stroke));
    };
    let fill = |pts: &[(f32, f32)]| {
        p.add(Shape::convex_polygon(pts.iter().map(|&(x, y)| at(x, y)).collect(), color, Stroke::NONE));
    };
    let boxed = |x0: f32, y0: f32, x1: f32, y1: f32, r: f32| {
        p.rect_stroke(Rect::from_min_max(at(x0, y0), at(x1, y1)), r * s, stroke, egui::StrokeKind::Middle);
    };

    match icon {
        Icon::Dashboard => {
            boxed(3.0, 3.0, 10.5, 12.0, 1.5);
            boxed(13.5, 3.0, 21.0, 8.0, 1.5);
            boxed(3.0, 15.0, 10.5, 21.0, 1.5);
            boxed(13.5, 11.0, 21.0, 21.0, 1.5);
        }
        Icon::Camera => {
            boxed(2.5, 6.0, 15.5, 18.0, 2.5);
            closed(&[(15.5, 11.0), (21.5, 7.5), (21.5, 16.5), (15.5, 13.0)]);
        }
        Icon::Console => {
            boxed(2.5, 4.0, 21.5, 20.0, 2.5);
            line(&[(6.5, 9.0), (10.0, 12.0), (6.5, 15.0)]);
            line(&[(12.0, 15.5), (17.0, 15.5)]);
        }
        Icon::Files => {
            closed(&[(3.0, 19.0), (3.0, 5.0), (9.0, 5.0), (11.5, 8.0), (21.0, 8.0), (21.0, 19.0)]);
        }
        Icon::Link => {
            // Funkwellen
            for r in [4.5, 9.0, 13.5] {
                let pts = (0..=12)
                    .map(|i| {
                        let a = (-135.0 + 90.0 * i as f32 / 12.0).to_radians();
                        at(12.0 + r * a.cos(), 19.0 + r * a.sin())
                    })
                    .collect();
                p.add(Shape::line(pts, stroke));
            }
            p.circle_filled(at(12.0, 19.0), 1.8 * s, color);
        }
        Icon::Up => line(&[(5.0, 15.0), (12.0, 8.0), (19.0, 15.0)]),
        Icon::Down => line(&[(5.0, 9.0), (12.0, 16.0), (19.0, 9.0)]),
        Icon::Left => line(&[(15.0, 5.0), (8.0, 12.0), (15.0, 19.0)]),
        Icon::Right => line(&[(9.0, 5.0), (16.0, 12.0), (9.0, 19.0)]),
        Icon::Play => fill(&[(7.0, 4.0), (20.0, 12.0), (7.0, 20.0)]),
        Icon::Pause => {
            fill(&[(6.0, 4.5), (10.0, 4.5), (10.0, 19.5), (6.0, 19.5)]);
            fill(&[(14.0, 4.5), (18.0, 4.5), (18.0, 19.5), (14.0, 19.5)]);
        }
        Icon::Stop => fill(&[(5.5, 5.5), (18.5, 5.5), (18.5, 18.5), (5.5, 18.5)]),
        Icon::Trash => {
            line(&[(4.0, 6.5), (20.0, 6.5)]);
            line(&[(9.0, 6.0), (9.0, 3.5), (15.0, 3.5), (15.0, 6.0)]);
            line(&[(6.0, 7.0), (7.0, 20.5), (17.0, 20.5), (18.0, 7.0)]);
            line(&[(10.0, 10.5), (10.0, 16.5)]);
            line(&[(14.0, 10.5), (14.0, 16.5)]);
        }
        Icon::Refresh => {
            let pts = (0..=24)
                .map(|i| {
                    let a = (-50.0 + 290.0 * i as f32 / 24.0).to_radians();
                    at(12.0 + 8.0 * a.cos(), 12.0 + 8.0 * a.sin())
                })
                .collect();
            p.add(Shape::line(pts, stroke));
            fill(&[(12.5, 2.0), (19.5, 3.0), (16.0, 9.0)]);
        }
        Icon::Backspace => {
            closed(&[(8.0, 5.0), (21.5, 5.0), (21.5, 19.0), (8.0, 19.0), (2.0, 12.0)]);
            line(&[(11.5, 9.0), (17.5, 15.0)]);
            line(&[(17.5, 9.0), (11.5, 15.0)]);
        }
        Icon::Enter => {
            line(&[(20.0, 5.0), (20.0, 13.0), (5.0, 13.0)]);
            line(&[(9.5, 8.5), (5.0, 13.0), (9.5, 17.5)]);
        }
        Icon::Shift => {
            closed(&[(12.0, 3.5), (21.0, 12.5), (16.0, 12.5), (16.0, 20.0), (8.0, 20.0), (8.0, 12.5), (3.0, 12.5)]);
        }
        Icon::Close => {
            line(&[(6.0, 6.0), (18.0, 18.0)]);
            line(&[(18.0, 6.0), (6.0, 18.0)]);
        }
        Icon::Plus => {
            line(&[(12.0, 5.0), (12.0, 19.0)]);
            line(&[(5.0, 12.0), (19.0, 12.0)]);
        }
        Icon::Minus => line(&[(5.0, 12.0), (19.0, 12.0)]),
        Icon::Check => line(&[(4.5, 12.5), (10.0, 18.0), (19.5, 6.5)]),
        Icon::Upload => {
            line(&[(12.0, 16.0), (12.0, 4.0)]);
            line(&[(7.0, 8.5), (12.0, 3.5), (17.0, 8.5)]);
            line(&[(4.0, 15.0), (4.0, 20.0), (20.0, 20.0), (20.0, 15.0)]);
        }
        Icon::Send => {
            closed(&[(3.0, 4.0), (21.0, 12.0), (3.0, 20.0), (6.5, 12.0)]);
            line(&[(6.5, 12.0), (14.0, 12.0)]);
        }
    }
}

/// Warnzeichen mit Ausrufezeichen für Meldungen und Fehlerkarten.
pub fn warning(p: &Painter, center: Pos2, size: f32, color: Color32) {
    let h = size / 2.0;
    p.add(Shape::closed_line(
        vec![pos2(center.x, center.y - h), pos2(center.x + h, center.y + h * 0.85), pos2(center.x - h, center.y + h * 0.85)],
        Stroke::new(2.0_f32, color),
    ));
    p.line_segment([center + vec2(0.0, -h * 0.25), center + vec2(0.0, h * 0.3)], Stroke::new(2.0_f32, color));
    p.circle_filled(center + vec2(0.0, h * 0.58), 1.4, color);
}
