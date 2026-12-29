//! The state correlated with every logged event and captured frame: what the screen shows, read
//! from the editor and the derived models, never including a source path.
use super::{Editor, sync::module_summary};
use crate::{state, state::tools, view};
use serde_json::{Value, json};

impl Editor {
    /// The state correlated with every event and captured frame; never includes source paths.
    pub(crate) fn snapshot(&self) -> Value {
        fn summarize_controls(
            controls: &[tools::ControlModel],
            curves: &mut Vec<Value>,
            pickers: &mut Vec<Value>,
            wheels: &mut Vec<Value>,
            tab_rows: &mut Vec<Value>,
            local: &tools::ControlsUi,
            entry: Option<&luxforge_core::EntryId>,
        ) {
            for control in state::control_tree::walk(controls) {
                match control {
                    tools::ControlModel::Curve(curve) => {
                        let parameter = &curve.channels[curve.selected_channel].parameter;
                        let sampled = local
                            .curve(&curve.id)
                            .and_then(|local| local.samples.get(parameter));
                        curves.push(json!({"action":curve.action,"parameter":parameter,
                            "channel":curve.selected_channel,"selected_point":curve.selected_point,
                            "point_count":curve.points.len(),"sample_count":curve.sampled.len(),
                            "sample_version":sampled.map(|sample| sample.version),
                            "sample_source":sampled.map(|sample| &sample.source),
                            "sample_source_entry":sampled.map(|sample| &sample.entry),
                            "sample_asset":sampled.map(|sample| &sample.asset),
                            "display_entry":entry,"dragging":curve.dragging,
                            "points":curve.points,"identity":curve.identity,
                            "background":curve.background,"points_open":curve.points_open,
                            "points_max":curve.points_max,"hint":curve.hint,
                            "result_count":curve.result.len(),
                            "splits":curve.regions.as_ref().map(|regions| regions.splits.iter()
                                .map(|split| split.value).collect::<Vec<_>>()),
                            "label_shown":curve.label_shown}));
                    }
                    tools::ControlModel::Wheel(wheel) => {
                        wheels.push(json!({"action":wheel.action,"label":wheel.label,
                            "hue_parameter":wheel.hue.parameter,"hue":wheel.hue.value,
                            "saturation_parameter":wheel.saturation.parameter,
                            "saturation":wheel.saturation.value,"radius":wheel.radius(),
                            "luminance":wheel.luminance.as_ref().map(|field| field.value),
                            "large":wheel.large,"dragging":wheel.dragging,
                            "reset":wheel.reset.as_ref().map(|reset| &reset.preset)}));
                    }
                    tools::ControlModel::Group(group) if group.selected.is_some() => {
                        tab_rows.push(json!({"group":group.id,"path":group.path,
                            "selected":group.selected,
                            "visible":group.visible_view().map(|view| &view.label),
                            "views":group.controls.iter().filter_map(|child| match child {
                                tools::ControlModel::Group(child) => Some(child),
                                _ => None,
                            }).map(|child| json!({"id":child.id,"label":child.label,"view":child.view}))
                            .collect::<Vec<_>>()}));
                    }
                    tools::ControlModel::Color(color) => {
                        pickers.push(json!({"action":color.action,"parameter":color.parameter,
                            "open":color.picker_open,"dragging":color.dragging,"rgb":color.rgb}));
                    }
                    _ => {}
                }
            }
        }
        let gallery = self
            .gallery_page()
            .and_then(view::gallery_page_info)
            .map(|info| {
                json!({"page":info.page,"count":info.count,
                "title":info.title,"state_count":info.state_count})
            });
        let tools_scroll = self
            .evidence
            .as_ref()
            .and_then(|evidence| evidence.tools_scroll);
        // Each control's local state, as three lists: a curve's channel, its selected point where it
        // has one, and whether a colour field's picker is open.
        let mut curve_channels = Vec::new();
        let mut curve_points = Vec::new();
        let mut picker_open = Vec::new();
        for ((action, parameter), local) in self.controls.ui.controls() {
            match local {
                tools::ControlUi::Curve(curve) => {
                    curve_channels.push(json!({"action":action,
                        "parameter":parameter,"channel":curve.channel}));
                    if let Some(point) = curve.point {
                        curve_points.push(json!({"action":action,
                            "parameter":parameter,"point":point}));
                    }
                }
                tools::ControlUi::Color(color) => picker_open.push(json!({"action":action,
                    "parameter":parameter,"open":color.open})),
            }
        }
        let entry = self.displayed_entry();
        let mut curves = Vec::new();
        let mut pickers = Vec::new();
        let mut wheels = Vec::new();
        let mut tab_rows = Vec::new();
        let mut selected_tab = serde_json::Map::new();
        // Every section's controls, the drawn ones as derived and a collapsed section's built now
        // from the same inputs, so a frame reports what an always-built section held.
        let inputs = self.inputs();
        let sections = self.workspace.tools.with_controls(&inputs);
        for reported in &sections {
            // A tabbed module's own row, as the session's view selection has it.
            if let tools::SectionLayout::Tabs { selected } = reported.section.layout {
                selected_tab.insert(reported.section.module_id.clone(), json!(selected));
            }
            summarize_controls(
                &reported.controls,
                &mut curves,
                &mut pickers,
                &mut wheels,
                &mut tab_rows,
                &self.controls.ui,
                entry.as_ref(),
            );
        }
        json!({"run_id":self.log.run_id,"mode":if self.evidence.is_some() {"evidence"} else {"editor"},"selection":self.shown_selection(),"orientation":self.activity.orientation,"phase":self.activity.phase,"requested_generation":self.activity.requested,"displayed_generation":self.activity.displayed,"displayed_draft_revision":self.presentation.displayed_draft_revision,"source_dimensions":self.activity.source_dimensions,"preview_dimensions":self.activity.preview_dimensions,"backend":self.activity.backend,"renderer":self.session.renderer,"status":self.status.text,"error_code":self.activity.error_code,"modules":module_summary(&self.modules),"controls":self.controls.fields.summary(),"control_ui":{"analysis_pending":self.controls.ui.analysis_pending,"analysis_reports":self.controls.ui.analysis_reports,"query_choices":self.controls.ui.query_choices,"group_expanded":self.controls.ui.group_expanded,"selected_tab":selected_tab,"wheels":wheels,"tab_rows":tab_rows,"curve_channels":curve_channels,"curve_points":curve_points,"picker_open":picker_open,"curves":curves,"pickers":pickers},"gallery":gallery,"tools_scroll":tools_scroll,"tools_notice":self.workspace.tools.notice,"crop":self.crop_summary(&sections),"masks":self.workspace.masks.summary(),"mask_draft":self.mask_draft_summary(),"mask_tool":self.mask_shape().map(|shape| shape.summary()),"mask_handles":self.resting.as_ref().map(|resting| json!({"summary":resting.mask.shape.summary(),"mapped":resting.mask.map.is_some(),"stale":resting.stale()})),"mask_overlay":self.mask_overlay_summary(),"corrections":self.corrections_summary(),"object_pick":self.object_pick_record(),"last_mask_request":self.mask_panel.last_request.as_ref().map(|(method, params)| json!({"method":method,"params":params})),"draft":self.draft_summary(),"stack":self.stack_summary(),"geometry":self.document.recipe.as_ref().and_then(|r|r.geometry.clone()),"workspace":serde_json::to_value(&self.session.workspace).unwrap_or(Value::Null),"developer":self.developer,"expanded":self.workspace.expanded(),"pickers":state::Workspace::pickers(&sections),"section_controls":state::Workspace::section_controls(&sections),"information":self.workspace.canvas.information,"notices":self.notice_titles(),"setup_sheet":self.workspace.setup_sheet.as_ref().map(crate::state::setup_sheet::SetupSheet::summary),"draft_bar":self.draft_bar_summary(),"compare":self.document.compare_return.is_some(),"comparison":self.session.preview.comparison,"compare_after":self.presentation.compare_after.as_ref().map(|after| json!(after.full().size())),"compare_after_reduced_at_fit":self.presentation.compare_after.as_ref().map(super::compare_after::CompareAfter::reduced_at_fit),"compare_hold":self.document.compare_hold,"compare_key_pending":self.compare_key.pending().is_some(),"render_error":self.render_error_summary(),"palette":{"open":self.palette.open,"query":self.palette.query},"presets":self.presets_summary(&sections),"histogram":self.histogram_summary(),"status_bar":self.status_bar_summary(),"reference":self.reference_summary(),"approximate_white_balance":self.presentation.presented_approximate_white_balance,"surface":self.surface_summary(),"minimap":self.minimap_summary(),"active":self.workspace.active(),"scopes":self.workspace.scopes(),"scratch":self.scratch_summary(),"capabilities":state::capabilities::summary(&self.capabilities,&self.modules,self.document.state.as_ref(),self.settings.flags.as_ref()),"performance":self.performance_summary(),"visibility":self.visibility.summary(),"job_monitoring":self.owner.job_monitor_stats(),"settings":self.settings_summary(),"usage":self.usage_summary(),"update":self.update_summary(),"move_to_applications":self.move_summary(),"preferences":self.preferences_summary(),"theme":self.theme_summary(),"export":self.export_summary(),"select":self.select_summary(),"select_introduction":self.introduction_summary(),"missing":self.missing_summary(),"long_work":self.long_work_summary(),"develop":self.develop_summary(),"copy_settings":self.copy_settings_summary(),"module_layout":self.module_layout_summary()})
    }

    /// The Presets section as the frame drew it: its rows, the create form and whether the section
    /// is expanded. `null` when no module declares a `presets` control. A collapsed section's
    /// library is read from the models built on demand, so its rows are reported expanded or not.
    pub(super) fn presets_summary(&self, sections: &[tools::SectionControls<'_>]) -> Value {
        sections
            .iter()
            .find_map(|reported| {
                tools::presets_in(&reported.controls)
                    .map(|presets| presets.summary(reported.section.expanded))
            })
            .unwrap_or(Value::Null)
    }

    /// The owner's colour scratch budget, which every preview and analysis render shares, as it
    /// stands when the frame is captured, with the high-water mark the renders behind that frame
    /// actually reached. A pass releases its reservation as soon as its chunk is done, so `in_use`
    /// here is normally zero; `peak` is the figure a resource measurement wants.
    pub(super) fn scratch_summary(&self) -> Value {
        let context = self.owner.render_context();
        let budget = context.scratch();
        json!({
            "target_bytes": budget.target(),
            "in_use_bytes": budget.in_use(),
            "peak_bytes": budget.peak(),
        })
    }

    /// The core draft this client holds, as `session.state` reports it. The desktop adopts every
    /// draft response into its own copy of the session, so a captured frame carries the identity,
    /// the fields, both revisions and the conflict state the gesture was evaluated against. An open
    /// gesture whose session copy has not caught up reports what the desktop itself knows, so a
    /// frame never shows "no draft" while one is plainly on screen.
    pub(super) fn draft_summary(&self) -> Value {
        match (&self.session.draft, self.slider_gesture()) {
            (Some(draft), _) => json!({
                "draft_id": draft.draft_id.as_str(),
                "action": draft.action,
                "fields": draft.fields,
                "base_revision": draft.base_revision,
                "draft_revision": draft.draft_revision,
                "conflicted": draft.conflicted,
            }),
            (None, Some(slider)) => self
                .core_gesture()
                .map(|gesture| gesture.draft.summary(&slider.action))
                .unwrap_or(Value::Null),
            (None, None) => Value::Null,
        }
    }

    /// The open mask gesture as a captured frame reports it: its shape, with the revision its core
    /// draft is based on and whether that draft is conflicted.
    pub(crate) fn mask_draft_summary(&self) -> Value {
        let Some(gesture) = self.core_gesture() else {
            return Value::Null;
        };
        let Some(mask) = gesture.mask() else {
            return Value::Null;
        };
        let mut summary = mask.shape.summary();
        if let Some(object) = summary.as_object_mut() {
            object.insert(
                "mapping".into(),
                mask.map
                    .as_ref()
                    .map(|map| map.summary())
                    .unwrap_or(Value::Null),
            );
            object.insert(
                "outline".into(),
                self.evidence
                    .as_ref()
                    .and_then(|e| e.sync.cursor.geometry())
                    .unwrap_or(Value::Null),
            );
            object.insert("base_revision".into(), json!(gesture.draft.base_revision));
            object.insert("conflicted".into(), json!(gesture.draft.conflicted));
        }
        summary
    }

    /// The histogram inspector as a captured frame reports it: its status, the render identity the
    /// counts belong to, all ten endpoint counters and the count one full-height bin stands for, so
    /// a frame's plot can be checked against an independent reduction of the same fixture. Beside
    /// them, where the inspector's words are drawn: `notice` is the text drawn inside the plot's own
    /// area (null while there is a report), and `tooltips` what the two triangles state on hover.
    /// The plot itself states nothing, so the summary carries no caption.
    pub(super) fn histogram_summary(&self) -> Value {
        let model = &self.workspace.histogram;
        let counters = &model.counters;
        let identity = match &model.identity {
            Some(identity) => {
                json!({"entry":identity.entry,"draft_revision":identity.draft_revision,"generation":identity.generation,"width":identity.width,"height":identity.height,"domain":luxforge_core::analysis::AnalysisDomain.as_str()})
            }
            None => Value::Null,
        };
        let tooltips =
            json!({"shadow":model.shadow_tooltip(),"highlight":model.highlight_tooltip()});
        // Which reduction gave the counts plotted: the reference renderer's, the GPU's over the
        // stack's tiles, or the GPU's of the frame in motion; and whether the GPU's are to come.
        let source = self
            .presentation
            .shown_analysis()
            .map(|analysis| analysis.source.as_str());
        json!({"status":model.status.as_str(),"stale":model.stale,"notice":model.notice(),"tooltips":tooltips,"identity":identity,"source":source,"gpu_counts_pending":self.gpu_counts_pending(),"plotted_max":model.plotted_max,"overview":model.overview,"reason":model.reason,"counters":{"r0":counters.r0,"g0":counters.g0,"b0":counters.b0,"r255":counters.r255,"g255":counters.g255,"b255":counters.b255,"any_shadow":counters.any_shadow,"any_highlight":counters.any_highlight,"all_shadow":counters.all_shadow,"all_highlight":counters.all_highlight,"both":counters.both},"overlay":self.overlay_summary()})
    }

    /// The clipping overlay a captured frame was drawn with: its cell grid, which flags it covers
    /// and whether its draw call was encoded with the displayed photograph.
    pub(super) fn overlay_summary(&self) -> Value {
        match &self.overlays.request {
            Some(request) => {
                let surface = self.overlay_surface();
                let assigned = surface.is_some();
                let version = surface.map(luxforge_ui::Frame::version);
                let gpu = luxforge_ui::surface_diagnostics(crate::view::canvas::DEVELOP_SURFACE);
                let clipping_drawn = surface
                    .is_some_and(|overlay| gpu.drawn_clipping_version == Some(overlay.version()));
                // Fit uses the surface's ordinary (non-viewport) path, which has no content ID.
                // Its exact photo Frame version and clipping Frame version still prove both draw
                // calls were encoded together.
                let drawn = clipping_drawn
                    && gpu
                        .drawn_content
                        .is_none_or(|content| content == self.presentation.presented_content)
                    && gpu.drawn_full_version
                        == self
                            .presentation
                            .presenter
                            .photo()
                            .map(luxforge_ui::Frame::version);
                json!({"cells":[request.cells_w,request.cells_h],"shadows":request.shadows,
                    "highlights":request.highlights,"generation":request.generation,
                    "approximate":request.approximate,
                    "source_assigned":assigned,"version":version,"drawn":drawn})
            }
            None => Value::Null,
        }
    }

    /// The photograph's surface as a captured frame reports it: the view it is drawn at, the preview
    /// generation whose raster it holds, that raster's size and version, how many rasters the
    /// surface has written into its texture and how many times the view has been built. Two frames
    /// with the same version and the same write count prove nothing was written between them,
    /// however often the view was rebuilt meanwhile.
    pub(super) fn surface_summary(&self) -> Value {
        let gpu = luxforge_ui::surface_diagnostics(crate::view::canvas::DEVELOP_SURFACE);
        let stage = self.gpu_stage();
        json!({
            "view": serde_json::to_value(&self.session.preview.view).unwrap_or(Value::Null),
            "generation": self.presentation.presented_generation,
            "raster": self.presentation.presenter.photo().map(|photo| {
                let (width, height) = photo.size();
                json!([width, height])
            }),
            "version": self.presentation.presenter.photo().map(luxforge_ui::Frame::version),
            "texture_writes": luxforge_ui::photo_surface::texture_writes(),
            "detail_updating":self.visible_detail_updating(),
            // The comparison's loading bar, and whether the comparison is waiting at all.
            "compare_loading": self.workspace.canvas.compare_loading,
            "compare_pending": self.comparison_pending(),
            // The bar over the photograph and the worker reading behind it, so a capture shows
            // which generation's exact phase it follows and how far that phase had got.
            "render_bar": self.activity.render_bar.map(|bar| json!({
                "generation": bar.generation,
                "fraction": bar.fraction,
            })),
            "render_progress": self.presentation.queue.progress().map(|progress| json!({
                "generation": progress.generation,
                "elapsed_ms": progress.elapsed.as_secs_f64() * 1000.0,
                "done": progress.counts.done,
                "planned": progress.counts.planned,
            })),
            "desired_view_dirty":self.view_plan.dirty,
            "view_plan_in_flight":self.view_plan.in_flight,
            "view_request_generation":self.view_plan.request_generation,
            // The open draft's newest tick holds its frame, or waits for its reference frame.
            "drag_frame_waiting":self.drag_frame_waiting(),
            "gpu": {
                "photo_writes":gpu.photo_writes,
                "upload_bytes":gpu.upload_bytes,
                "full_resident_bytes":gpu.full_resident_bytes,
                "mip_resident_bytes":gpu.mip_resident_bytes,
                "mip_generations":gpu.mip_generations,
                "stage_resident_bytes":gpu.stage_resident_bytes,
                "retiring_bytes":gpu.retiring_bytes,
                "deferred_uploads":gpu.deferred_uploads,
                "rejected_full_uploads":gpu.rejected_full_uploads,
                "gpu_retirement_failures":gpu.gpu_retirement_failures,
                "drawn_frames":gpu.drawn_frames,
                "blank_photo_draws":gpu.blank_photo_draws,
                "stale_photo_draws":gpu.stale_photo_draws,
                "drawn_stale_photo":gpu.drawn_stale_photo,
                "drawn_photo_blank":gpu.drawn_photo_blank,
                // A percentage view drawn short of what it shows, and a frame that drew the CPU
                // frame or nothing where the GPU's picture had been and was still asked for.
                "uncovered_photo_draws":gpu.uncovered_photo_draws,
                "drawn_photo_uncovered":gpu.drawn_photo_uncovered,
                "gpu_lapsed_draws":gpu.gpu_lapsed_draws,
                "drawn_gpu_lapse":gpu.drawn_gpu_lapse,
                "drawn_fallback_content":gpu.drawn_fallback_content,
                "drawn_content":gpu.drawn_content,
                "drawn_full_version":gpu.drawn_full_version,
                "drawn_clipping_version":gpu.drawn_clipping_version,
                // The GPU stage, beside the photo-texture figures: which path drew the photograph,
                // why a frame handed a GPU plan drew the CPU frame instead, the boundary the GPU
                // output was drawn from, and the GPU-preview budget's own figures.
                "drawing_path":gpu.drawn_path.map(luxforge_gpu::DrawingPath::as_str),
                "gpu_fallback":gpu.gpu_fallback.map(gpu_fallback),
                // Whether the GPU stage can draw at all on the surface's device: `unchecked`
                // before the first photograph, `available`, or the reason every frame is the
                // CPU's, and whether the launch refused it (`--no-gpu-render`).
                "stage":{"state":stage.as_str(),"refused":stage.refused()},
                // Why the desktop hands the surface no plan, or why the open gesture's newest
                // tick took the CPU path: the GPU stage refused, the plan's own reason, a boundary
                // not held yet, the converter's reason or the surface's fallback.
                "plan_fallback":self.gpu_plan_fallback().map(|reason| json!({"reason":reason})),
                // What the status bar says of that reason beside its render slot, when it lasts:
                // the phrase and tooltip of the same frame, `null` when it says nothing.
                "fallback_notice":state::status::Fallback::evidence(self.workspace.status.fallback.as_ref()),
                "drawn_gpu_boundary":gpu.drawn_gpu_boundary,
                // The draft revision of the plan whose output was drawn, and the boundary a plan
                // last evaluated, drawn or held behind the CPU frame.
                "drawn_gpu_revision":gpu.drawn_gpu_tag,
                "gpu_ready_boundary":gpu.gpu_ready_boundary,
                "gpu_preview_compiles":gpu.gpu_preview_compiles,
                "gpu_preview_compiled":gpu.gpu_preview_compiled,
                "gpu_preview_compile_max_us":gpu.gpu_preview_compile_max_us,
                "gpu_preview_compile_last_us":gpu.gpu_preview_compile_last_us,
                // What the compile thread still has to compile, and the newest warm list it has
                // been handed beside the desktop's own.
                "gpu_preview_compile_pending":gpu.gpu_preview_compile_pending,
                "gpu_preview_warmed":gpu.gpu_preview_warmed,
                "gpu_preview_warm":self.gpu.warm().map(luxforge_gpu::GpuWarm::version),
                // The compile thread's warm-up running, or its last: its lists' sequences, when
                // the open stack's part and the whole had compiled.
                "warm_up":super::gpu_warm::evidence(self.gpu_warm_up_figures()),
                // The photograph at rest is the reference frame while the GPU's picture at rest
                // compiles its programs, which the status bar's notice says.
                "rest_compiling":self.gpu_rest_compiling(),
                "gpu_preview_frame_us":gpu.gpu_preview_frame_us,
                "gpu_preview_done_us":gpu.gpu_preview_done_us,
                // What the evaluation of the GPU frame drawn did: refits, rebinds, links run,
                // lights encoded or restored, the window's texels.
                "gpu_evaluation":gpu.gpu_evaluation.as_ref().map(super::gpu_preview::evaluation_record),
                // The clipping marks the GPU frame drawn carried, which stand for the overlay over it:
                // approximate, per pixel of the stage the plan draws.
                "clipping_marks":gpu.drawn_clipping_marks.map(|[shadows, highlights]| json!({"shadows":shadows,"highlights":highlights,"approximate":true})),
                // A settle's dissolve from the GPU frame to the CPU frame, as the draw drew it.
                "dissolve":gpu.drawn_dissolve.map(|dissolve| json!({"from":dissolve.from,
                    "to":dissolve.to,"gpu_boundary":dissolve.gpu_boundary,
                    "progress":dissolve.progress()})),
                // Where the photograph on screen comes from: `rest`, the committed stack's picture
                // at rest the GPU drew in tiles; `view`, the committed stack's view plan the GPU
                // drew at rest; `gesture`, a gesture's GPU frame; `reference`, the CPU's frame.
                "picture":self.picture_source(&gpu),
                // The picture at rest in tiles handed to the surface, how far it has got, and its
                // dissolve over the view plan's frame, as the draw drew it.
                "rest":gpu.gpu_rest.map(|rest| json!({"version":rest.version,"tiles":rest.tiles,
                    "drawn":rest.drawn,"done":rest.done,"waiting":rest.waiting,
                    "dissolving":rest.dissolving,"prepare_ms":rest.prepare_us as f64 / 1000.0,
                    "attribution":super::gpu_preview::rest_attribution(&rest),
                    "fallback":rest.fallback.map(gpu_fallback)})),
                "drawn_rest":gpu.drawn_rest,
                // The picture at rest a percentage view drew as its region's backdrop.
                "drawn_backdrop":gpu.drawn_backdrop,
                "backdrop_draws":gpu.backdrop_draws,
                // Compare's After side while Compare is shown: `rest` or `view` for the GPU picture
                // of the stack Compare began over, retained, `retained` for its retained frame.
                "compare":self.presentation.compare_after.as_ref().map(|_| {
                    let after = luxforge_ui::surface_diagnostics(crate::view::canvas::COMPARE_SURFACE);
                    let picture = match after.drawn_path {
                        None => Value::Null,
                        Some(luxforge_gpu::DrawingPath::Cpu) => json!("retained"),
                        Some(_) if after.drawn_rest.is_some() => json!("rest"),
                        Some(_) => json!("view"),
                    };
                    json!({"picture":picture,"drawn_rest":after.drawn_rest,
                        "drawn_gpu_boundary":after.drawn_gpu_boundary,
                        "rest":after.gpu_rest.map(|rest| json!({"version":rest.version,
                            "done":rest.done,"tiles":rest.tiles}))})
                }),
                "rest_dissolve":gpu.drawn_rest_dissolve.map(|dissolve| json!({"from":dissolve.from,
                    "to":dissolve.to,"progress":dissolve.progress()})),
                "gpu_preview_budget_bytes":gpu.gpu_preview_budget_bytes,
                "gpu_preview_in_use_bytes":gpu.gpu_preview_in_use_bytes,
                // Of the figure in use, the slots' pools of scratch textures, each counted once.
                "gpu_preview_scratch_bytes":gpu.gpu_preview_scratch_bytes,
                "gpu_preview_peak_bytes":gpu.gpu_preview_peak_bytes,
                "gpu_preview_passes":gpu.gpu_preview_passes,
                "gpu_preview_spatial_passes":gpu.gpu_preview_spatial_passes,
                "gpu_identity":self.evidence.as_ref().is_some_and(|evidence| evidence.gpu_identity.is_some()),
                // The open gesture's GPU preview: its held boundary, the plan's revision, why the
                // latest tick took the CPU path, and its tick counts; and the warm list's version.
                "gpu_preview":self.gpu.summary(),
                // The high-zoom minimap's overview: what the minimap shows, the lifecycle's
                // settled and pending overviews and counters, and what the surface holds.
                "minimap_overview":self.minimap_overview_summary(&gpu),
                // At a percentage zoom of 100% or more: the region of the output stage the view
                // shows now, and the region the plan handed to the surface draws, which holds it;
                // both `[x0, y0, x1, y1]`.
                "visible_region":self.presentation.dimensions
                    .and_then(|stage| self.desired_view_for(stage))
                    .map(|rect| [rect.x0, rect.y0, rect.x1(), rect.y1()]),
                "plan_region":self.surfaces().gpu
                    .and_then(|plan| plan.region)
                    .map(|region| region.rect),
                // The settle hand-off: the dissolve the desktop hands the surface and the last settle.
                "settle":self.gpu_settle.summary(),
            },
            "views": self.log.loop_timing.get().views,
        })
    }

    /// Where the photograph the surface drew last comes from, as `state.surface.gpu.picture` names
    /// it: `rest` for the committed stack's picture at rest in tiles, `view` for its view plan
    /// drawn at rest, `gesture` for a gesture's GPU frame, `reference` for the CPU's frame, and
    /// `null` before one is drawn.
    pub(super) fn picture_source(
        &self,
        drawn: &luxforge_ui::photo_surface::SurfaceDiagnostics,
    ) -> Value {
        use luxforge_gpu::DrawingPath;
        match drawn.drawn_path {
            None => Value::Null,
            Some(DrawingPath::Cpu) => json!("reference"),
            Some(DrawingPath::Gpu) if drawn.drawn_rest.is_some() => json!("rest"),
            Some(DrawingPath::Gpu) if self.gpu_rest_plan().is_some() => json!("view"),
            Some(DrawingPath::Gpu) => json!("gesture"),
        }
    }

    /// The reference renderer's frame as a captured frame reports it: the bounds the view reduces
    /// it to, which the GPU's picture at rest is planned at too, whether the texture on screen is
    /// smaller than its stage, and whether it is a drag's display-size proxy, in a session the GPU
    /// does not draw at all, with why it approximates the exact render at that size.
    pub(super) fn reference_summary(&self) -> Value {
        let bounds = self.proxy_bounds();
        let proxy = self.presentation.presented_proxy;
        json!({
            "bounds": bounds.map(|bounds| json!({"width":bounds.width,"height":bounds.height})),
            "reduced": self.presentation.presented_reduced,
            "proxy": proxy.is_some(),
            "proxy_approximate_reason": proxy.and_then(|proxy| proxy.reason()),
        })
    }

    /// The status bar as the captured frame drew it: its message and the renderer's figure for the
    /// picture on screen.
    pub(super) fn status_bar_summary(&self) -> Value {
        let model = &self.workspace.status;
        json!({"message":model.message,"render":model.render,"fallback":state::status::Fallback::evidence(model.fallback.as_ref()),"stale":state::status::Fallback::evidence(model.stale.as_ref()),"gpu_ms":model.gpu_us.map(|us| us as f64 / 1000.0),"render_ms":self.activity.render.map(|time| time.ms),"render_approximate":self.activity.render.map(|time| time.approximate)})
    }

    /// The notices the captured frame drew, by title, so a frame's chrome is observable.
    pub(super) fn notice_titles(&self) -> Value {
        Value::Array(
            self.workspace
                .canvas
                .notices
                .iter()
                .map(|notice| Value::from(notice.title.clone()))
                .collect(),
        )
    }

    /// The bar over the canvas while a draft is open, as the captured frame drew it: its lead in the
    /// accent, what a mask gesture edits beside it, its readout and how it ends. `null` with no
    /// draft open.
    pub(super) fn draft_bar_summary(&self) -> Value {
        match &self.workspace.canvas.draft_bar {
            Some(bar) => json!({"title":bar.title,"subject":bar.subject,"kind":bar.kind,
                "readout":bar.readout,"can_apply":bar.can_apply,"done":bar.done,
                "conflicted":bar.conflicted,
                "crop_ratios":bar.crop_ratios.iter().map(|ratio| json!({"label":ratio.label,"selected":ratio.chosen})).collect::<Vec<_>>() }),
            None => Value::Null,
        }
    }

    /// The failure the notices were derived from, as its code, detail and data.
    pub(super) fn render_error_summary(&self) -> Value {
        match &self.presentation.render_error {
            Some(error) => {
                json!({"code":error.kind.code(),"detail":error.detail,"data":error.data})
            }
            None => Value::Null,
        }
    }

    /// The committed stack the captured frame belongs to: the revision, the current entry and every
    /// layer's identity, effect and payload, so evidence can prove that an edit updated one layer in
    /// place instead of appending another.
    pub(super) fn stack_summary(&self) -> Value {
        match &self.document.state {
            Some(state) => {
                let layers: Vec<Value> = state
                    .current_entry
                    .snapshot
                    .recipe
                    .layers
                    .iter()
                    .map(|layer| {
                        json!({"id":layer.id.as_str(),"effect":layer.effect_id,"payload":layer.payload,"mask":layer.mask.as_ref().map(luxforge_core::MaskId::as_str),"artifacts":layer.artifacts})
                    })
                    .collect();
                let rendered = self
                    .evidence
                    .as_ref()
                    .and_then(|evidence| evidence.recorded.rendered_entry.as_ref());
                let displayed = rendered.map(|entry| json!({
                    "entry": entry.id.as_str(),
                    "snapshot": entry.snapshot.id.as_str(),
                    "dimensions": self.presentation.dimensions,
                    "layers": entry.snapshot.recipe.layers.iter().map(|layer| json!({"id":layer.id.as_str(),"effect":layer.effect_id,"payload":layer.payload,"mask":layer.mask.as_ref().map(luxforge_core::MaskId::as_str),"artifacts":layer.artifacts})).collect::<Vec<_>>(),
                }));
                json!({"revision":state.revision,"entry":state.current_entry.id.as_str(),"label":state.current_entry.label,"layers":layers,"displayed":displayed})
            }
            None => Value::Null,
        }
    }

    /// The crop draft as a captured frame reports it, so a rendered frame correlates with the
    /// rectangle, angle and output size that produced it.
    pub(super) fn crop_summary(&self, sections: &[tools::SectionControls<'_>]) -> Value {
        match self
            .core_gesture()
            .and_then(|gesture| Some((gesture.crop()?, &gesture.draft)))
            .filter(|_| self.crop().is_some())
        {
            Some((crop, draft)) => {
                let mut summary = crop.summary(draft);
                if let Some(object) = summary.as_object_mut() {
                    object.insert("drafting".into(), Value::from(true));
                    object.insert("guide".into(), Value::from(self.crop_section.guide));
                    object.insert("option".into(), Value::from(self.crop_section.option));
                    object.insert("space".into(), Value::from(self.crop_section.space));
                    object.insert("paused".into(), Value::from(!self.at_current()));
                    object.insert(
                        "input_stage_loaded".into(),
                        Value::from(self.presentation.presenter.stage().is_some()),
                    );
                    // Which phase of the stage is on screen, and the size of the frame drawn:
                    // the display-size proxy at Fit, the exact stage at a percentage zoom.
                    object.insert("input_stage_frame".into(), self.crop_stage_frame_summary());
                    object.insert("section".into(), self.crop_section_summary(sections));
                }
                summary
            }
            None => {
                json!({"drafting":false,"section":self.crop_section_summary(sections)})
            }
        }
    }

    /// What the crop section shows, exactly as its model derived it for the frame on screen: the
    /// chosen ratio chip, the lock, the angle's box and rail, and whether its controls act. A
    /// capture of the section is checked against these.
    pub(super) fn crop_section_summary(&self, sections: &[tools::SectionControls<'_>]) -> Value {
        sections
            .iter()
            .flat_map(|reported| reported.controls.iter())
            .find_map(|control| match control {
                state::tools::ControlModel::CropFrame(model) => Some(model),
                _ => None,
            })
            .map_or(Value::Null, |model| {
                json!({
                    "drafting": model.drafting,
                    "enabled": model.enabled,
                    "chosen": model.presets.iter().find(|chip| chip.chosen).map(|chip| chip.label.clone()),
                    "locked": model.locked,
                    "can_swap": model.can_swap,
                    "angle": model.angle.as_ref().map(|angle| angle.edit.text(&angle.display).to_owned()),
                    "rail": model.angle.as_ref().map(|angle| angle.value),
                    "guide": model.guide,
                })
            })
    }
}

/// A GPU-stage fallback as evidence records it: its reason, and for the budget or the texture
/// limit the figures that refused it.
fn gpu_fallback(fallback: luxforge_gpu::GpuFallback) -> Value {
    use luxforge_gpu::GpuFallback;
    match fallback {
        GpuFallback::BudgetExceeded {
            requested,
            in_use,
            budget,
        } => json!({"reason":fallback.as_str(),"requested_bytes":requested,
            "in_use_bytes":in_use,"budget_bytes":budget}),
        GpuFallback::TextureLimit {
            width,
            height,
            limit,
        } => json!({"reason":fallback.as_str(),"width":width,"height":height,"limit":limit}),
        GpuFallback::BufferLimit { bytes, limit } => {
            json!({"reason":fallback.as_str(),"bytes":bytes,"limit_bytes":limit})
        }
        GpuFallback::BoundaryUploading { uploaded, bytes }
        | GpuFallback::SourceUploading { uploaded, bytes } => {
            json!({"reason":fallback.as_str(),"uploaded_bytes":uploaded,"bytes":bytes})
        }
        GpuFallback::NoAdapter
        | GpuFallback::DeviceLost
        | GpuFallback::PipelineFailed
        | GpuFallback::Compiling
        | GpuFallback::SourceMissing
        | GpuFallback::LightPending
        | GpuFallback::Drawing => json!({"reason":fallback.as_str()}),
    }
}
