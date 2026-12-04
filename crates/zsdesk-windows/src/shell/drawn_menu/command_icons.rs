use super::{Action, Canvas, Color, RectF};

/// Outline icons use a 16-DIP design grid shared by the Shell command bar and
/// menu body. Draw them at the monitor's scale, including disabled contrast.
pub(super) struct Icon<'a, 'b> {
    pub cv: &'a Canvas<'b>,
    pub rect: RectF,
    pub ink: Color,
    pub accent: Color,
    pub paper: Color,
}

impl Icon<'_, '_> {
    fn box_at(&self, x: f32, y: f32, w: f32, h: f32) -> RectF {
        let s = self.rect.w / 16.;
        RectF::new(self.rect.x + s * x, self.rect.y + s * y, s * w, s * h)
    }
    fn outline(&self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
        let s = self.rect.w / 16.;
        self.cv
            .stroke_round(self.box_at(x, y, w, h), s * r, color, s);
    }
    fn line(&self, points: &[(f32, f32)], color: Color) {
        let s = self.rect.w / 16.;
        for pair in points.windows(2) {
            let (x, y) = pair[0];
            let (u, v) = pair[1];
            self.cv.line(
                self.rect.x + x * s,
                self.rect.y + y * s,
                self.rect.x + u * s,
                self.rect.y + v * s,
                color,
                s,
            );
        }
    }
    pub fn toolbar(&self, action: Action) {
        let (ink, blue) = (self.ink, self.accent);
        match action {
            Action::Copy => {
                self.line(
                    &[
                        (5., 4.5),
                        (3., 4.5),
                        (1.5, 6.),
                        (1.5, 13.),
                        (3., 14.5),
                        (8., 14.5),
                        (9.5, 13.),
                    ],
                    ink,
                );
                self.outline(6., 1., 9., 11., 2., blue);
            }
            Action::Cut => {
                self.line(&[(3.5, 0.5), (10.5, 10.5)], ink);
                self.line(&[(12.5, 0.5), (5.5, 10.5)], ink);
                self.outline(1., 10., 6., 6., 3., blue);
                self.outline(9., 10., 6., 6., 3., blue);
            }
            Action::Rename => {
                self.line(
                    &[
                        (9., 2.5),
                        (2., 2.5),
                        (0.5, 4.),
                        (0.5, 12.),
                        (2., 13.5),
                        (9., 13.5),
                    ],
                    ink,
                );
                self.line(
                    &[
                        (12.5, 2.5),
                        (14., 2.5),
                        (15.5, 4.),
                        (15.5, 12.),
                        (14., 13.5),
                        (12.5, 13.5),
                    ],
                    ink,
                );
                self.line(&[(2.75, 11.), (5.35, 4.65), (8., 11.)], blue);
                self.line(&[(3.7, 8.5), (7.1, 8.5)], blue);
                self.line(&[(10.5, 0.5), (10.5, 15.5)], blue);
                self.line(&[(8., 0.5), (13., 0.5)], blue);
                self.line(&[(8., 15.5), (13., 15.5)], blue);
            }
            Action::Share => {
                self.line(
                    &[
                        (7., 2.5),
                        (3., 2.5),
                        (1.5, 4.),
                        (1.5, 13.),
                        (3., 14.5),
                        (12., 14.5),
                        (13.5, 13.),
                        (13.5, 11.),
                    ],
                    ink,
                );
                self.line(
                    &[
                        (10.5, 1.5),
                        (15.5, 6.5),
                        (10.5, 11.),
                        (10.5, 8.),
                        (8., 8.),
                        (5.5, 9.),
                        (4.5, 10.5),
                        (5., 7.),
                        (7., 5.),
                        (10.5, 4.5),
                        (10.5, 1.5),
                    ],
                    blue,
                );
            }
            Action::Delete => {
                self.line(
                    &[
                        (5.5, 2.5),
                        (6., 1.),
                        (7., 0.5),
                        (9., 0.5),
                        (10., 1.),
                        (10.5, 2.5),
                    ],
                    ink,
                );
                self.line(&[(0.5, 2.5), (15.5, 2.5)], ink);
                self.line(
                    &[
                        (2., 3.),
                        (3.5, 14.),
                        (4.5, 15.5),
                        (11.5, 15.5),
                        (12.5, 14.),
                        (14., 3.),
                    ],
                    ink,
                );
                self.line(&[(6.5, 6.), (6.5, 12.)], ink);
                self.line(&[(9.5, 6.), (9.5, 12.)], ink);
            }
        }
    }
    pub(super) fn command(&self, command: zsdesk_core::model::explorer::CommandBarItem) {
        use zsdesk_core::model::explorer::CommandBarItem::*;
        let (ink, accent) = (self.ink, self.accent);
        match command {
            Cut => self.toolbar(Action::Cut),
            Copy => self.toolbar(Action::Copy),
            Rename => self.toolbar(Action::Rename),
            Share => self.toolbar(Action::Share),
            Delete => self.toolbar(Action::Delete),
            New => { self.body("newfolder"); }
            Sort => { self.body("arrange"); }
            Paste => {
                self.outline(2.5, 2.5, 11., 12.5, 2., ink);
                self.cv.round(self.box_at(5., 1., 6., 3.), self.rect.w/16., self.paper);
                self.outline(5., 1., 6., 3., 1., accent);
            }
            NewFolder | ExtractHere => {
                self.line(&[(1.,5.),(1.,3.),(6.,3.),(8.,5.),(14.,5.),(15.,6.),(15.,14.),(1.,14.),(1.,5.)],ink);
                self.line(&[(3.,6.5),(7.,6.5)],accent);
                if command == ExtractHere {
                    self.line(&[(10.,6.5),(10.,11.5)],accent);
                    self.line(&[(7.5,9.),(10.,11.5),(12.5,9.)],accent);
                } else {
                    self.line(&[(8.,10.),(12.,10.)],accent);
                    self.line(&[(10.,8.),(10.,12.)],accent);
                }
            }
            View => {
                for y in [3.,8.,13.] {
                    self.line(&[(1.,y),(3.,y)],accent);
                    self.line(&[(5.,y),(15.,y)],ink);
                }
            }
            PreviewPane | DetailsPane => {
                self.outline(1.,2.,14.,12.,2.,ink);
                self.line(&[(9.,2.),(9.,14.)],accent);
                if command == DetailsPane {
                    for y in [5.,8.,11.] { self.line(&[(10.5,y),(13.,y)],accent); }
                }
            }
            More => {
                for x in [1.5,7.,12.5] { self.cv.round(self.box_at(x,7.,2.,2.),self.rect.w/16.,ink); }
            }
        }
    }

    /// Icons offered for user-defined command-bar buttons; keys come from
    /// `zsdesk_core::model::explorer::CUSTOM_COMMAND_ICONS`. Unknown keys draw
    /// the terminal icon.
    pub(super) fn custom(&self, key: &str) {
        let (ink, accent) = (self.ink, self.accent);
        let circle = |cx: f32, cy: f32, r: f32, color: Color| self.outline(cx - r, cy - r, 2. * r, 2. * r, r, color);
        let dot = |cx: f32, cy: f32, r: f32, color: Color| self.cv.round(self.box_at(cx - r, cy - r, 2. * r, 2. * r), self.rect.w / 16. * r, color);
        match key {
            "code" => {
                self.line(&[(5., 4.), (1.5, 8.), (5., 12.)], ink);
                self.line(&[(11., 4.), (14.5, 8.), (11., 12.)], ink);
                self.line(&[(9.5, 2.5), (6.5, 13.5)], accent);
            }
            "sparkle" => {
                self.line(&[(6.5, 1.), (8., 5.), (12., 6.5), (8., 8.), (6.5, 12.), (5., 8.), (1., 6.5), (5., 5.), (6.5, 1.)], accent);
                self.line(&[(12.5, 10.), (12.5, 15.)], ink);
                self.line(&[(10., 12.5), (15., 12.5)], ink);
            }
            "robot" => {
                self.outline(1.5, 5., 13., 9.5, 2.5, ink);
                self.line(&[(8., 5.), (8., 2.5)], ink);
                dot(8., 2., 1., ink);
                dot(5.5, 9.5, 1.2, accent);
                dot(10.5, 9.5, 1.2, accent);
            }
            "play" => {
                self.line(&[(4., 2.), (13.5, 8.), (4., 14.), (4., 2.)], ink);
                self.line(&[(6.5, 6.), (9.5, 8.), (6.5, 10.)], accent);
            }
            "bolt" => self.line(&[(9.5, 1.), (3.5, 9.), (8., 9.), (6.5, 15.), (12.5, 7.), (8., 7.), (9.5, 1.)], accent),
            "gear" => {
                circle(8., 8., 4.5, ink);
                circle(8., 8., 1.8, accent);
                for step in 0..8 {
                    let angle = step as f32 * std::f32::consts::FRAC_PI_4;
                    let (sin, cos) = angle.sin_cos();
                    self.line(&[(8. + 4.5 * cos, 8. + 4.5 * sin), (8. + 7. * cos, 8. + 7. * sin)], ink);
                }
            }
            "wrench" => {
                self.line(&[(1.5, 14.5), (8., 8.)], ink);
                self.line(&[(9., 1.5), (7.5, 3.5), (8., 6.5), (10., 8.), (12.5, 8.5), (14.5, 7.)], accent);
                self.line(&[(9., 1.5), (11.5, 1.5), (11., 4.5), (12., 5.), (14.5, 4.5), (14.5, 7.)], accent);
            }
            "git" => {
                circle(4.5, 3., 1.8, ink);
                circle(4.5, 13., 1.8, ink);
                circle(11.5, 5.5, 1.8, accent);
                self.line(&[(4.5, 4.8), (4.5, 11.2)], ink);
                self.line(&[(11.5, 7.3), (11.5, 8.5), (9., 10.5), (6., 11.5)], accent);
            }
            "package" => {
                self.line(&[(8., 1.), (15., 4.5), (15., 11.5), (8., 15.), (1., 11.5), (1., 4.5), (8., 1.)], ink);
                self.line(&[(1., 4.5), (8., 8.), (15., 4.5)], ink);
                self.line(&[(8., 8.), (8., 15.)], ink);
                self.line(&[(4.5, 2.75), (11.5, 6.25)], accent);
            }
            "globe" => {
                circle(8., 8., 7., ink);
                self.outline(4.5, 1., 7., 14., 3.5, accent);
                self.line(&[(1., 8.), (15., 8.)], accent);
            }
            "bug" => {
                self.outline(4.5, 4., 7., 11., 3.5, ink);
                for (a, b) in [((1.5, 7.), (4.5, 8.)), ((14.5, 7.), (11.5, 8.)), ((1.5, 12.5), (4.5, 11.5)), ((14.5, 12.5), (11.5, 11.5))] {
                    self.line(&[a, b], ink);
                }
                self.line(&[(6.5, 4.5), (5., 1.5)], accent);
                self.line(&[(9.5, 4.5), (11., 1.5)], accent);
                self.line(&[(8., 7.), (8., 14.)], accent);
            }
            "script" => {
                self.line(&[(3., 1.), (10., 1.), (13., 4.), (13., 15.), (3., 15.), (3., 1.)], ink);
                self.line(&[(10., 1.), (10., 4.), (13., 4.)], ink);
                self.line(&[(5.5, 7.5), (10.5, 7.5)], accent);
                self.line(&[(5.5, 10.), (10.5, 10.)], accent);
                self.line(&[(5.5, 12.5), (8.5, 12.5)], accent);
            }
            "star" => {
                let points: Vec<(f32, f32)> = (0..=10).map(|i| {
                    let angle = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.;
                    let radius = if i % 2 == 0 { 7. } else { 3. };
                    (8. + radius * angle.cos(), 8.6 + radius * angle.sin())
                }).collect();
                self.line(&points, accent);
            }
            "folder" => {
                self.line(&[(1., 5.), (1., 3.), (6., 3.), (8., 5.), (14., 5.), (15., 6.), (15., 14.), (1., 14.), (1., 5.)], ink);
                self.line(&[(3., 6.5), (7., 6.5)], accent);
            }
            "rocket" => {
                self.line(&[(8., 1.), (11., 5.), (11., 11.), (5., 11.), (5., 5.), (8., 1.)], ink);
                self.line(&[(5., 7.5), (2.5, 10.5), (2.5, 13.), (5., 11.)], ink);
                self.line(&[(11., 7.5), (13.5, 10.5), (13.5, 13.), (11., 11.)], ink);
                circle(8., 6.5, 1.3, accent);
                self.line(&[(6.8, 12.5), (8., 15.), (9.2, 12.5)], accent);
            }
            _ => {
                self.outline(1., 2., 14., 12., 2., ink);
                self.line(&[(4., 6.), (6.5, 8.), (4., 10.)], accent);
                self.line(&[(8., 10.5), (12., 10.5)], ink);
            }
        }
    }

    pub fn body(&self, verb: &str) -> bool {
        let (ink, blue) = (self.ink, self.accent);
        match verb {
            "newfolder" => {
                self.outline(0., 0., 15., 15., 7.5, ink);
                self.line(&[(4., 7.5), (11., 7.5)], blue);
                self.line(&[(7.5, 4.), (7.5, 11.)], blue);
            }
            "groupby" => {
                for top in [1.5, 9.5] {
                    self.line(
                        &[(4., top), (1.5, top), (1.5, top + 5.), (4., top + 5.)],
                        blue,
                    );
                    self.line(&[(5., top + 1.), (15., top + 1.)], ink);
                    self.line(&[(5., top + 4.), (15., top + 4.)], ink);
                }
            }
            "arrange" => {
                self.line(&[(0.5, 6.5), (4.5, 2.5), (8.5, 6.5)], ink);
                self.line(&[(4.5, 2.5), (4.5, 14.)], ink);
                self.line(&[(7.5, 9.5), (11.5, 13.5), (15.5, 9.5)], blue);
                self.line(&[(11.5, 2.), (11.5, 13.5)], blue);
            }
            "sharewith" => self.toolbar(Action::Share),
            "pintohomefile" => self.line(
                &[
                    (8., 0.5),
                    (10.4, 5.3),
                    (15.5, 6.4),
                    (11.6, 10.2),
                    (12.5, 15.1),
                    (8., 12.7),
                    (3.5, 15.1),
                    (4.4, 10.2),
                    (0.5, 6.4),
                    (5.6, 5.3),
                    (8., 0.5),
                ],
                blue,
            ),
            "openas" => {
                for y in [1., 6., 11.] {
                    self.outline(1., y, 4., 4., 1., ink);
                }
                self.line(&[(6., 2.5), (15., 2.5)], ink);
                self.line(&[(6., 7.5), (8., 7.5)], ink);
                self.cv
                    .round(self.box_at(7., 7., 9., 9.), self.rect.w * 4.5 / 16., blue);
                let white = self.paper;
                self.line(&[(10., 13.5), (13., 10.5), (10., 10.5)], white);
                self.line(&[(13., 10.5), (13., 13.)], white);
            }
            "copyaspath" => {
                self.outline(0., 2., 16., 12., 3., ink);
                self.line(&[(2.5, 4.5), (4.5, 11.5)], blue);
                self.line(&[(5.5, 4.5), (7.5, 11.5)], blue);
                self.line(&[(9.5, 11.5), (10.5, 10.5)], blue);
                self.line(&[(12., 10.5), (13., 11.5)], blue);
            }
            "zsdesk.more" => {
                self.line(
                    &[
                        (7., 1.5),
                        (3., 1.5),
                        (1.5, 3.5),
                        (1.5, 12.5),
                        (3., 14.5),
                        (12.5, 14.5),
                        (14.5, 12.5),
                        (14.5, 9.),
                    ],
                    ink,
                );
                self.line(&[(1.5, 8.5), (5., 8.5), (7.5, 10.5), (7.5, 14.5)], ink);
                self.line(&[(9., 1.5), (14.5, 1.5), (14.5, 7.)], blue);
                self.line(&[(14., 2.), (8.5, 7.5)], blue);
            }
            "properties" => self.cv.glyph("\u{E90F}", self.rect, self.rect.w, ink),
            _ => return false,
        }
        true
    }
}
