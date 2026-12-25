//! Exact-coordinate horizontal tree layout and native Rune `canvas_vector` edge renderer.
//! Shared by Settings -> Servers network topology and the Page Overview horizontal tree.

use rune::{El, VectorScene, VectorShape, VectorStroke, canvas_vector};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct NodeBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl NodeBox {
    pub(crate) fn center_y(&self) -> f32 {
        self.y + self.h * 0.5
    }

    pub(crate) fn left_port(&self) -> [f32; 2] {
        [self.x, self.center_y()]
    }

    pub(crate) fn right_port(&self) -> [f32; 2] {
        [self.x + self.w, self.center_y()]
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TreeSpec {
    pub width: f32,
    pub height: f32,
    pub children: Vec<usize>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LayoutParams {
    pub col_gap: f32,
    pub row_gap: f32,
    pub tree_gap: f32,
    pub pad_x: f32,
    pub pad_y: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct TreeLayout {
    pub boxes: Vec<NodeBox>,
    pub width: f32,
    pub height: f32,
}

pub(crate) fn layout_forest(
    nodes: &[TreeSpec],
    roots: &[usize],
    params: LayoutParams,
) -> TreeLayout {
    let n = nodes.len();
    let mut boxes = vec![NodeBox::default(); n];
    let mut subtree_h = vec![0.0_f32; n];
    let mut active_children = vec![Vec::new(); n];
    let mut state = vec![0u8; n]; // 0 = unvisited, 1 = visiting, 2 = done
    let mut accepted_roots = Vec::new();

    for &root in roots {
        if root < n && state[root] == 0 {
            accepted_roots.push(root);
            measure_node(
                root,
                nodes,
                params.row_gap,
                &mut state,
                &mut active_children,
                &mut subtree_h,
            );
        }
    }

    let mut cursor_y = params.pad_y;
    for (idx, &root) in accepted_roots.iter().enumerate() {
        if idx > 0 {
            cursor_y += params.tree_gap;
        }
        place_node(
            root,
            params.pad_x,
            cursor_y,
            nodes,
            &active_children,
            &subtree_h,
            params,
            &mut boxes,
        );
        cursor_y += subtree_h[root];
    }

    let mut max_right = 0.0_f32;
    let mut max_bottom = 0.0_f32;
    for b in &boxes {
        if b.w > 0.0 && b.h > 0.0 {
            max_right = max_right.max(b.x + b.w);
            max_bottom = max_bottom.max(b.y + b.h);
        }
    }
    let width = if max_right > 0.0 {
        (max_right + params.pad_x).max(1.0)
    } else {
        (params.pad_x * 2.0).max(1.0)
    };
    let height = if max_bottom > 0.0 {
        (max_bottom + params.pad_y).max(1.0)
    } else {
        (params.pad_y * 2.0).max(1.0)
    };
    TreeLayout {
        boxes,
        width,
        height,
    }
}

fn measure_node(
    idx: usize,
    nodes: &[TreeSpec],
    row_gap: f32,
    state: &mut [u8],
    active_children: &mut [Vec<usize>],
    subtree_h: &mut [f32],
) {
    state[idx] = 1;
    let mut kids = Vec::new();
    let mut children_h = 0.0_f32;
    for &child in &nodes[idx].children {
        if child < nodes.len() && state[child] == 0 {
            if !kids.is_empty() {
                children_h += row_gap;
            }
            measure_node(child, nodes, row_gap, state, active_children, subtree_h);
            children_h += subtree_h[child];
            kids.push(child);
        }
    }
    subtree_h[idx] = nodes[idx].height.max(children_h);
    active_children[idx] = kids;
    state[idx] = 2;
}

#[allow(clippy::too_many_arguments)]
fn place_node(
    idx: usize,
    x: f32,
    top_y: f32,
    nodes: &[TreeSpec],
    active_children: &[Vec<usize>],
    subtree_h: &[f32],
    params: LayoutParams,
    boxes: &mut [NodeBox],
) {
    let w = nodes[idx].width;
    let h = nodes[idx].height;
    let span = subtree_h[idx];
    boxes[idx] = NodeBox {
        x,
        y: top_y + (span - h) * 0.5,
        w,
        h,
    };

    let kids = &active_children[idx];
    if kids.is_empty() {
        return;
    }
    let children_h: f32 =
        kids.iter().map(|&c| subtree_h[c]).sum::<f32>() + params.row_gap * (kids.len() - 1) as f32;
    let child_x = x + w + params.col_gap;
    let mut child_y = top_y + (span - children_h) * 0.5;
    for &child in kids {
        place_node(
            child,
            child_x,
            child_y,
            nodes,
            active_children,
            subtree_h,
            params,
            boxes,
        );
        child_y += subtree_h[child] + params.row_gap;
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CurveEdge {
    pub from: [f32; 2],
    pub to: [f32; 2],
    pub color: rune::Color,
    pub width: f32,
    pub draw_ports: bool,
}

pub(crate) fn build_edge_scene(width: f32, height: f32, edges: &[CurveEdge]) -> VectorScene {
    let mut scene = VectorScene::new(width.max(1.0), height.max(1.0));
    for edge in edges {
        let [x1, y1] = edge.from;
        let [x2, y2] = edge.to;
        let d = if (y2 - y1).abs() < 0.25 {
            format!("M {x1:.2} {y1:.2} L {x2:.2} {y2:.2}")
        } else {
            let dx = ((x2 - x1).abs() * 0.52).max(16.0);
            format!(
                "M {x1:.2} {y1:.2} C {:.2} {y1:.2} {:.2} {y2:.2} {x2:.2} {y2:.2}",
                x1 + dx,
                x2 - dx
            )
        };
        scene = scene
            .shape(VectorShape::svg(&d).stroke(VectorStroke::new(edge.color, edge.width).round()));
        if edge.draw_ports {
            scene = scene
                .shape(VectorShape::circle(edge.from, 2.5).fill_color(edge.color))
                .shape(VectorShape::circle(edge.to, 2.5).fill_color(edge.color));
        }
    }
    scene
}

pub(crate) fn edge_layer(scene: &VectorScene, width: f32, height: f32) -> El {
    canvas_vector(scene, 0.0)
        .inert()
        .absolute(0., 0.)
        .size(width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlaps(a: NodeBox, b: NodeBox) -> bool {
        let ox = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
        let oy = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
        ox > 0.01 && oy > 0.01
    }

    fn assert_layout_invariants(
        layout: &TreeLayout,
        parent_child: &[(usize, usize)],
        edges: &[CurveEdge],
    ) {
        for (i, &b) in layout.boxes.iter().enumerate() {
            assert!(
                b.x >= -0.01
                    && b.y >= -0.01
                    && b.x + b.w <= layout.width + 0.01
                    && b.y + b.h <= layout.height + 0.01,
                "box {i} {b:?} escaped canvas ({}, {})",
                layout.width,
                layout.height
            );
            for (j, &other) in layout.boxes.iter().enumerate().skip(i + 1) {
                assert!(
                    !overlaps(b, other),
                    "boxes {i} {b:?} and {j} {other:?} overlap"
                );
            }
        }
        for &(p, c) in parent_child {
            let pb = layout.boxes[p];
            let cb = layout.boxes[c];
            assert!(
                pb.x + pb.w < cb.x,
                "expected strict left-to-right ordering: parent={pb:?} child={cb:?}"
            );
        }
        for (edge, &(p, c)) in edges.iter().zip(parent_child.iter()) {
            assert!((edge.from[1] - layout.boxes[p].center_y()).abs() < 0.01);
            assert!((edge.to[1] - layout.boxes[c].center_y()).abs() < 0.01);
        }
    }

    #[test]
    fn layout_forest_aligns_ports_prevents_overlap_and_handles_cycles() {
        let params = LayoutParams {
            col_gap: 48.0,
            row_gap: 10.0,
            tree_gap: 16.0,
            pad_x: 12.0,
            pad_y: 8.0,
        };

        // Single node
        let single = vec![TreeSpec {
            width: 120.0,
            height: 36.0,
            children: vec![],
        }];
        let single_layout = layout_forest(&single, &[0], params);
        assert_layout_invariants(&single_layout, &[], &[]);
        assert!((single_layout.width - 144.0).abs() < 0.01);
        assert!((single_layout.height - 52.0).abs() < 0.01);

        // Multi-branch fanout + multi-hop relay tree + cycle guard
        let multi = vec![
            TreeSpec {
                width: 128.0,
                height: 38.0,
                children: vec![1, 2, 3],
            },
            TreeSpec {
                width: 224.0,
                height: 38.0,
                children: vec![4],
            },
            TreeSpec {
                width: 224.0,
                height: 38.0,
                children: vec![],
            },
            TreeSpec {
                width: 224.0,
                height: 38.0,
                children: vec![0], // back-edge cycle must be ignored safely
            },
            TreeSpec {
                width: 224.0,
                height: 38.0,
                children: vec![],
            },
        ];
        let layout = layout_forest(&multi, &[0], params);
        let pairs = [(0, 1), (0, 2), (0, 3), (1, 4)];
        let edges: Vec<CurveEdge> = pairs
            .iter()
            .map(|&(p, c)| CurveEdge {
                from: layout.boxes[p].right_port(),
                to: layout.boxes[c].left_port(),
                color: rune::Color::WHITE,
                width: 1.5,
                draw_ports: true,
            })
            .collect();
        assert_layout_invariants(&layout, &pairs, &edges);

        // Root is centered vertically against its direct children's bounding span.
        let children_mid = (layout.boxes[1].y + layout.boxes[3].y + layout.boxes[3].h) * 0.5;
        assert!((layout.boxes[0].center_y() - children_mid).abs() < 0.01);

        let scene = build_edge_scene(layout.width, layout.height, &edges);
        assert!(!scene.is_empty());
        assert_eq!(scene.view_box(), [layout.width, layout.height]);

        // Multi-root forest
        let forest = vec![
            TreeSpec {
                width: 172.0,
                height: 52.0,
                children: vec![1],
            },
            TreeSpec {
                width: 176.0,
                height: 52.0,
                children: vec![2, 3],
            },
            TreeSpec {
                width: 244.0,
                height: 48.0,
                children: vec![],
            },
            TreeSpec {
                width: 244.0,
                height: 34.0,
                children: vec![],
            },
            TreeSpec {
                width: 172.0,
                height: 52.0,
                children: vec![5],
            },
            TreeSpec {
                width: 176.0,
                height: 52.0,
                children: vec![],
            },
        ];
        let flayout = layout_forest(&forest, &[0, 4], params);
        let fpairs = [(0, 1), (1, 2), (1, 3), (4, 5)];
        let fedges: Vec<CurveEdge> = fpairs
            .iter()
            .map(|&(p, c)| CurveEdge {
                from: flayout.boxes[p].right_port(),
                to: flayout.boxes[c].left_port(),
                color: rune::Color::WHITE,
                width: 1.5,
                draw_ports: true,
            })
            .collect();
        assert_layout_invariants(&flayout, &fpairs, &fedges);
    }
}
