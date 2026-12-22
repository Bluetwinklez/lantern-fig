//! Each registered command is classified here by its effects. Plugin admission uses exact ids.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CommandAccess {
    DefaultRead,
    ExplicitRead,
    Write,
    ShippedLibrary,
    Unavailable,
}

use self::CommandAccess::*;

#[rustfmt::skip]
const DEFAULT_READ: &[&str] = &[
    "annotation.categories", "annotation.list", "board.mindMapOutline", "board.templates", "branch.list", "codeConnect.list",
    "comment.list", "comment.people", "component.list", "component.properties", "design.rules", "dev.compare",
    "devMode.measurements", "devResource.list", "doc.list", "frame.presets", "image.data", "inspect.assets", "inspect.code",
    "inspect.componentCode", "inspect.contrast", "inspect.designContext", "inspect.properties", "inspect.readyForDev",
    "instance.exposed", "measure.distances", "measure.padding", "node.find", "node.get", "page.list", "paint.documentColors",
    "responsive.list", "selection.colors", "style.list", "text.missingFonts", "text.usedFonts", "variable.list",
    "version.list", "view.get",
];

#[rustfmt::skip]
const EXPLICIT_READ: &[&str] = &[
    "codeConnect.export", "component.playground", "design.assert", "design.audit", "inspect.compare", "library.list",
    "library.updates", "library.usage", "proto.evaluate", "shapeBuilder.regions", "variable.export",
    "vector.edit.bounds", "vector.edit.state",
];

#[rustfmt::skip]
const WRITE: &[&str] = &[
    "align.bottom", "align.hcenter", "align.left", "align.right", "align.top", "align.vcenter", "annotation.add",
    "annotation.addCategory", "annotation.edit", "annotation.editCategory", "annotation.remove", "annotation.removeCategory",
    "arrange.back", "arrange.backward", "arrange.forward", "arrange.front", "arrange.packH", "arrange.packV",
    "arrange.reorder", "arrange.roundToPixels", "arrange.spacing", "arrange.tidy", "board.addConnected", "board.codeBlock",
    "board.connector", "board.ink", "board.label", "board.link", "board.mindMap", "board.mindMapAdd", "board.mindMapLayout",
    "board.mindMapMove", "board.nextSticky", "board.reattach", "board.reshape", "board.setColor", "board.setLanguage",
    "board.setStyle", "board.shape", "board.stamp", "board.sticky", "board.table", "board.tableEdit", "board.template",
    "bool.exclude", "bool.flatten", "bool.intersect", "bool.subtract", "bool.union", "codeConnect.import",
    "codeConnect.remove", "codeConnect.set", "component.addProperty", "component.addVariant", "component.bindProperty",
    "component.combineVariants", "component.create", "component.createMultiple", "component.createSet",
    "component.deleteProperty", "component.detach", "component.editProperty", "component.exposeInstance",
    "component.hideWhenPublishing", "component.makeSlot", "component.pushChanges", "component.removeSlot",
    "component.resetInstance", "component.resetOverride", "component.restoreMain", "design.configure", "design.fix",
    "dev.resolveChange", "devMode.addMeasurement", "devMode.removeMeasurement", "devResource.add", "devResource.edit",
    "devResource.remove", "distribute.horizontal", "distribute.vertical", "edit.cut", "edit.delete", "edit.duplicate",
    "edit.duplicateAsInstances", "edit.pasteProperties", "effect.add", "effect.move", "effect.paste", "effect.remove",
    "effect.set", "export.add", "export.remove", "export.update", "fill.add", "fill.move", "fill.paste", "fill.pattern",
    "fill.remove", "fill.set", "frame.create", "frame.swapOrientation", "grid.add", "grid.move", "grid.remove", "guide.add",
    "guide.clear", "guide.move", "guide.remove", "guide.select", "image.adjust", "image.crop", "image.place",
    "image.replace", "image.vectorize", "instance.create", "instance.place", "instance.resetSlot", "instance.setProperties",
    "instance.slotInsert", "instance.swap", "instance.swapAt", "layers.reparent", "layout.add", "layout.detachAbsolutes",
    "layout.fixSweep", "layout.remove", "layout.removeAll", "layout.setTrack", "layout.suggest", "library.acceptUpdates",
    "library.aliasVariable", "library.applyStyle", "library.bindVariable", "library.extendCollection", "library.import",
    "library.importVariable", "library.place", "library.relink", "library.remove", "library.setVariableMode", "library.swap",
    "library.swapAt", "motion.clip", "motion.clipDelete", "motion.clipUpdate", "motion.keyframe", "motion.keyframeDelete",
    "motion.keyframeEase", "motion.keyframeMove", "motion.replace", "motion.timeline", "motion.track", "node.create",
    "node.reorder", "node.reparent", "node.set", "object.batchRename", "object.convertToFrame", "object.convertToGroup",
    "object.convertToSection", "object.flipH", "object.flipV", "object.frameSelection", "object.group", "object.hideOthers",
    "object.mask", "object.moveToPage", "object.opacityKeys", "object.rasterize", "object.releaseMask", "object.removeFill",
    "object.removeFrame", "object.removeStroke", "object.rename", "object.resizeToFit", "object.rotate180",
    "object.rotateLeft", "object.rotateRight", "object.setThumbnail", "object.swapFillStroke", "object.toggleLock",
    "object.toggleVisible", "object.ungroup", "object.unlockAll", "object.wrapInSection", "page.add", "page.delete",
    "page.duplicate", "page.move", "page.rename", "page.select", "page.setBackground", "page.setOpening", "proto.action.add",
    "proto.action.move", "proto.action.remove", "proto.action.set", "proto.conditional.addBlock",
    "proto.conditional.removeBlock", "proto.conditional.setCondition", "proto.flow.add", "proto.flow.remove",
    "proto.flow.rename", "proto.interaction.add", "proto.interaction.clear", "proto.interaction.remove",
    "proto.interaction.set", "proto.settings", "responsive.rule", "responsive.set", "section.toggleContents", "select.add",
    "select.all", "select.area", "select.byName", "select.children", "select.inverse", "select.layersAt", "select.matching",
    "select.next", "select.none", "select.parent", "select.previous", "select.remove", "select.sameEffect",
    "select.sameFill", "select.sameFont", "select.sameInstance", "select.sameProperties", "select.sameStroke",
    "select.sameText", "select.set", "selection.applyColorStyle", "selection.bindColorVariable",
    "selection.createColorStyle", "selection.detachColor", "selection.selectColor", "selection.setPaint", "shape.arrow",
    "shape.ellipse", "shape.line", "shape.polygon", "shape.rectangle", "shape.star", "shapeBuilder.merge",
    "shapeBuilder.remove", "stroke.add", "stroke.brush", "stroke.move", "stroke.paste", "stroke.remove", "stroke.set",
    "stroke.widthProfile", "style.apply", "style.bind", "style.create", "style.delete", "style.detach", "style.duplicate",
    "style.move", "style.renameFolder", "style.update", "table.create", "table.edit", "table.mergeCells", "table.splitCell",
    "text.alignCenter", "text.alignJustify", "text.alignLeft", "text.alignRight", "text.bold", "text.bulletList",
    "text.calculate", "text.case", "text.caseLower", "text.caseOriginal", "text.caseSmallCaps", "text.caseTitle",
    "text.caseUpper", "text.create", "text.decoration", "text.direction", "text.directionAuto", "text.directionLtr",
    "text.directionRtl", "text.fit", "text.italic", "text.lineHeightDown", "text.lineHeightUp", "text.link",
    "text.listIndent", "text.listOutdent", "text.listStyle", "text.maxLines", "text.numberList", "text.onPath",
    "text.paragraphIndent", "text.paragraphSpacing", "text.pathOptions", "text.preview", "text.refit", "text.removeFromPath", "text.set",
    "text.setFeatures", "text.setVariations", "text.sizeDown", "text.sizeUp", "text.strikethrough", "text.style",
    "text.trackingDown", "text.trackingUp", "text.underline", "text.weightDown", "text.weightUp", "text.wordBreak",
    "text.wrapStyle", "transform.move", "transform.moveTo", "transform.nudge", "transform.nudgeSize", "transform.resize",
    "transform.rotate", "transform.scale", "variable.addMode", "variable.bind", "variable.create",
    "variable.createCollection", "variable.delete", "variable.deleteCollection", "variable.duplicate",
    "variable.extendCollection", "variable.import", "variable.move", "variable.moveMode", "variable.removeMode",
    "variable.renameCollection", "variable.renameMode", "variable.resetOverride", "variable.set", "variable.setMode",
    "variable.sort", "variable.sortCollections", "variable.update", "vector.create", "vector.deleteHeal",
    "vector.edit.addVertex", "vector.edit.bend", "vector.edit.connect", "vector.edit.cornerRadius", "vector.edit.cut",
    "vector.edit.delete", "vector.edit.erase", "vector.edit.mirroring", "vector.edit.moveHandles",
    "vector.edit.moveVertices", "vector.edit.nudge", "vector.edit.paint", "vector.edit.pen", "vector.edit.position",
    "vector.edit.resize", "vector.edit.rotate", "vector.edit.setHandle", "vector.edit.smooth", "vector.edit.strokeCap",
    "vector.edit.strokeJoin", "vector.edit.transform", "vector.edit.widthPoint", "vector.fillRule", "vector.flatten",
    "vector.join", "vector.offset", "vector.outlineStroke", "vector.reverse", "vector.reverseLoop", "vector.simplify",
    "vector.smoothJoin", "view.pan", "view.set", "view.zoomAt", "view.zoomFit", "view.zoomIn", "view.zoomOut",
    "view.zoomSelection",
];

#[rustfmt::skip]
const SHIPPED_LIBRARY: &[&str] = &[
    "library.add",
];

#[rustfmt::skip]
const UNAVAILABLE: &[&str] = &[
    "app.actions", "app.preferences", "board.grid", "board.linkPreview", "board.openLink", "board.timer", "board.timerState",
    "board.vote", "board.voteResults", "branch.archive", "branch.create", "branch.merge", "branch.open", "branch.review",
    "branch.updateFromMain", "collab.cursor", "collab.cursorChat", "collab.diff", "collab.files", "collab.follow",
    "collab.forgetFile", "collab.host", "collab.join", "collab.leave", "collab.manageFile", "collab.openFile",
    "collab.peers", "collab.publish", "collab.reconnect", "collab.recoverFile", "collab.registerLinks",
    "collab.removePerson", "collab.report", "collab.serverFiles", "collab.serverInfo", "collab.share", "collab.spotlight",
    "collab.stop", "command.batch", "comment.add", "comment.delete", "comment.edit", "comment.link", "comment.markRead",
    "comment.move", "comment.next", "comment.open", "comment.prompt", "comment.react", "comment.reply", "comment.resolve",
    "comment.zoom", "component.goToMain", "data.fill", "dev.focus", "dev.unfocus", "doc.home", "doc.nextTab",
    "doc.previousTab", "doc.switch", "edit.copy", "edit.copyProperties", "edit.findReplace", "edit.paste",
    "edit.pasteDesignLayers", "edit.pasteOver", "edit.pasteReplace", "edit.pickColor", "edit.redo", "edit.repeat",
    "edit.setDefaultProperties", "edit.undo", "effect.copy", "file.close", "file.colorProfile", "file.duplicate",
    "file.export", "file.exportAssets", "file.exportFramesPdf", "file.exportLayers", "file.exportPrototypeHtml",
    "file.exportSvg", "file.fontReport", "file.import", "file.markSaved", "file.moveTab", "file.new", "file.newBoard",
    "file.newFromTemplate", "file.open", "file.openRecent", "file.placeImage", "file.recover", "file.refresh", "file.rename",
    "file.revert", "file.save", "file.saveAs", "file.saveVersion", "file.versionHistory", "fill.copy",
    "help.about", "help.gettingStarted", "help.page", "help.shortcuts", "image.deletePreset",
    "image.editInLanternPhoto", "image.presets", "image.savePreset", "image.syncEdits", "layers.collapseAll",
    "libraries.open", "libraries.publish", "library.check", "library.publish", "library.publishToServer", "plugin.close",
    "plugin.directory.install", "plugin.directory.list", "plugin.directory.publish", "plugin.directory.unpublish",
    "plugin.event", "plugin.import", "plugin.list", "plugin.remove", "plugin.run", "plugin.ui", "plugins.manage",
    "plugins.runLast", "pref.agents", "pref.autoSave", "pref.autoUpdateCheck", "pref.highContrast", "pref.highlightHover", "pref.invertZoom",
    "pref.keepTool", "pref.language", "pref.liveDrag", "pref.nudge", "pref.numberKeysOpacity", "pref.publishServer",
    "pref.reduceMotion", "pref.renameDuplicates", "pref.scrollWheelZoom", "pref.shortcut", "pref.shortcutsReset",
    "pref.showDimensions", "pref.startOnHome", "pref.uiScale", "pref.uiScaleDown", "pref.uiScaleReset", "pref.uiScaleUp",
    "pref.userName", "pref.wheelStepsFields", "proto.closePreview", "proto.link", "proto.linkNotice", "proto.present",
    "proto.presentOptions", "proto.preview", "session.restore", "shapeBuilder.mode", "stroke.copy", "template.list",
    "text.edit.begin", "text.edit.caret", "text.edit.end", "text.edit.insert", "text.edit.key", "text.edit.preedit",
    "text.edit.selectLine", "text.edit.selectWord", "text.edit.selection", "text.endPreview", "text.fonts", "text.loadFont",
    "text.openLink", "text.rescanFonts", "tool.annotation", "tool.arrow", "tool.codeBlock", "tool.comment", "tool.connector",
    "tool.crosshair", "tool.ellipse", "tool.eraser", "tool.frame", "tool.hand", "tool.highlighter", "tool.ink",
    "tool.inkLasso", "tool.line", "tool.marker", "tool.mindMap", "tool.move", "tool.pen", "tool.pencil", "tool.pencilBrush",
    "tool.pens", "tool.place", "tool.polygon", "tool.rectangle", "tool.scale", "tool.scaleAnchor", "tool.section",
    "tool.set", "tool.shape", "tool.shapeBuilder", "tool.slice", "tool.stamp", "tool.star", "tool.sticky", "tool.text",
    "tool.textOnPath", "transform.rotationOrigin", "transform.setRotationOrigin", "vector.edit.begin", "vector.edit.end",
    "vector.edit.lasso", "vector.edit.penEnd", "vector.edit.select", "vector.edit.selectAll", "vector.edit.tool",
    "version.autosave", "version.delete", "version.duplicate", "version.exitPreview", "version.preview", "version.rename",
    "version.restore", "view.assets", "view.autoHideNavBar", "view.comments", "view.contextMenu", "view.design",
    "view.designPrototype", "view.devMode", "view.frameOutlines", "view.fullscreen", "view.layers", "view.layoutGrids",
    "view.leftSidebar", "view.maskOutlines", "view.minimize", "view.multiplayerCursors", "view.nextFrame", "view.nextPage",
    "view.nextRegion", "view.outlines", "view.outlinesHiddenLayers", "view.outlinesObjectBounds", "view.outlinesSelection",
    "view.panelWidths", "view.pixelGrid", "view.pixelPreview", "view.prevFrame", "view.prevPage", "view.previousRegion",
    "view.proofSrgb", "view.prototype", "view.rulers", "view.slices", "view.snapGeometry", "view.snapObjects",
    "view.snapPixel", "view.themeDark", "view.themeLight", "view.themeSystem", "view.toggleUi", "view.zoom100",
    "view.zoom200", "view.zoom50", "widget.click", "widget.hover", "widget.insert", "widget.list", "widget.menu",
    "widget.setText", "window.focus", "window.new",
    #[cfg(not(target_arch = "wasm32"))]
    "font.download",
    #[cfg(not(target_arch = "wasm32"))]
    "font.downloads",
    #[cfg(not(target_arch = "wasm32"))]
    "icons.download",
    #[cfg(not(target_arch = "wasm32"))]
    "icons.insert",
    #[cfg(not(target_arch = "wasm32"))]
    "icons.libraries",
    #[cfg(not(target_arch = "wasm32"))]
    "icons.search",
];

const CLASSES: &[(CommandAccess, &[&str])] = &[
    (DefaultRead, DEFAULT_READ),
    (ExplicitRead, EXPLICIT_READ),
    (Write, WRITE),
    (ShippedLibrary, SHIPPED_LIBRARY),
    (Unavailable, UNAVAILABLE),
];

pub(super) fn classify(command: &str) -> Option<CommandAccess> {
    CLASSES.iter().find_map(|&(access, ids)| ids.contains(&command).then_some(access))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_registered_command_has_exactly_one_plugin_classification() {
        for spec in crate::all_commands() {
            let matches = CLASSES.iter().flat_map(|&(_, ids)| ids.iter().copied()).filter(|&id| id == spec.id).count();
            assert_eq!(matches, 1, "{}", spec.id);
            if matches!(classify(spec.id), Some(DefaultRead | ExplicitRead)) {
                assert!(!spec.history, "{} is classified as read-only", spec.id);
            }
        }
        for &(_, ids) in CLASSES {
            for &id in ids {
                assert!(crate::find_command(id).is_some(), "unknown command in plugin policy: {id}");
            }
        }
    }
}
