import SwiftUI
import UniformTypeIdentifiers

/// Native iPad workspace for PhotoLight.
///
/// This view is deliberately separate from the current egui entry point while the Rust
/// command/render bridge is being built. It establishes the native layout and reusable
/// inspector patterns without pretending that placeholder controls are connected to edits.
struct PhotoLightWorkspace: View {
    @State private var selectedSection: WorkspaceSection = .library
    @State private var selectedTool: EditorTool = .adjustments
    @State private var showCommandSearch = false
    @State private var showImport = false
    @State private var showExport = false
    @State private var inspectorExpanded = true
    @State private var filmstripExpanded = true

    var body: some View {
        NavigationSplitView {
            sidebar
                .navigationSplitViewColumnWidth(min: 210, ideal: 238, max: 280)
        } detail: {
            workspace
        }
        .preferredColorScheme(.dark)
        .tint(Color(red: 0.34, green: 0.62, blue: 0.96))
        .sheet(isPresented: $showCommandSearch) {
            CommandSearchSheet()
                .presentationDetents([.medium, .large])
        }
        .fileImporter(isPresented: $showImport, allowedContentTypes: [.image], allowsMultipleSelection: true) { _ in
            // Connected to the Rust import command in the native bridge phase.
        }
        .confirmationDialog("Export", isPresented: $showExport, titleVisibility: .visible) {
            Button("Export Current Photo") { }
            Button("Cancel", role: .cancel) { }
        }
    }

    private var sidebar: some View {
        List(selection: $selectedSection) {
            Section {
                Label("Library", systemImage: "square.grid.2x2")
                    .tag(WorkspaceSection.library)
                Label("Albums", systemImage: "rectangle.stack")
                    .tag(WorkspaceSection.albums)
                Label("People", systemImage: "person.2")
                    .tag(WorkspaceSection.people)
                Label("Map", systemImage: "map")
                    .tag(WorkspaceSection.map)
            }
            Section("Workspace") {
                Label("Edit", systemImage: "slider.horizontal.3")
                    .tag(WorkspaceSection.edit)
                Label("Crop & Geometry", systemImage: "crop.rotate")
                    .tag(WorkspaceSection.geometry)
                Label("Masks", systemImage: "circle.lefthalf.filled")
                    .tag(WorkspaceSection.masks)
                Label("Retouch", systemImage: "bandage")
                    .tag(WorkspaceSection.retouch)
                Label("Presets & Looks", systemImage: "square.grid.3x3")
                    .tag(WorkspaceSection.presets)
            }
            Section("Manage") {
                Label("Metadata & Keywords", systemImage: "tag")
                    .tag(WorkspaceSection.metadata)
                Label("Versions & History", systemImage: "clock.arrow.circlepath")
                    .tag(WorkspaceSection.history)
                Label("Activity", systemImage: "list.bullet.rectangle")
                    .tag(WorkspaceSection.activity)
                Label("Settings", systemImage: "gearshape")
                    .tag(WorkspaceSection.settings)
            }
        }
        .listStyle(.sidebar)
        .safeAreaInset(edge: .bottom) {
            HStack {
                Image(systemName: "photo")
                    .foregroundStyle(.secondary)
                VStack(alignment: .leading, spacing: 2) {
                    Text("PhotoLight")
                        .font(.headline)
                    Text("Photo library")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button { showImport = true } label: {
                    Image(systemName: "plus")
                }
                .buttonStyle(.borderless)
            }
            .padding()
            .background(.bar)
        }
    }

    private var workspace: some View {
        VStack(spacing: 0) {
            toolbar
            Divider()
            HStack(spacing: 0) {
                editorCanvas
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                if inspectorExpanded {
                    Divider()
                    inspector
                        .frame(width: 330)
                        .transition(.move(edge: .trailing))
                }
            }
            Divider()
            if filmstripExpanded {
                filmstrip
                    .frame(height: 112)
                    .transition(.move(edge: .bottom))
            }
        }
        .background(Color(red: 0.075, green: 0.078, blue: 0.085))
        .animation(.snappy(duration: 0.22), value: inspectorExpanded)
        .animation(.snappy(duration: 0.22), value: filmstripExpanded)
    }

    private var toolbar: some View {
        HStack(spacing: 12) {
            Text(selectedSection.title)
                .font(.headline)
                .lineLimit(1)
            Spacer(minLength: 8)
            Button { showCommandSearch = true } label: {
                Label("Commands", systemImage: "command")
            }
            .keyboardShortcut("k", modifiers: [.command])
            Button { } label: {
                Image(systemName: "arrow.uturn.backward")
            }
            .help("Undo")
            Button { } label: {
                Image(systemName: "arrow.uturn.forward")
            }
            .help("Redo")
            Divider().frame(height: 22)
            Button { filmstripExpanded.toggle() } label: {
                Image(systemName: "rectangle.bottomthird.inset.filled")
            }
            Button { inspectorExpanded.toggle() } label: {
                Image(systemName: "sidebar.right")
            }
            Button { showExport = true } label: {
                Label("Export", systemImage: "square.and.arrow.up")
            }
            .buttonStyle(.borderedProminent)
        }
        .buttonStyle(.plain)
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .background(.bar)
    }

    private var editorCanvas: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                ForEach(EditorTool.allCases) { tool in
                    Button {
                        selectedTool = tool
                    } label: {
                        Image(systemName: tool.symbol)
                            .frame(width: 34, height: 30)
                            .background(selectedTool == tool ? Color.white.opacity(0.14) : .clear, in: RoundedRectangle(cornerRadius: 7))
                    }
                    .buttonStyle(.plain)
                    .help(tool.title)
                }
                Spacer()
                Text("Fit")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 8)

            ZStack {
                Color(red: 0.045, green: 0.047, blue: 0.052)
                VStack(spacing: 12) {
                    Image(systemName: "photo")
                        .font(.system(size: 48, weight: .ultraLight))
                        .foregroundStyle(.white.opacity(0.25))
                    Text("Choose a photo to begin editing")
                        .font(.callout)
                        .foregroundStyle(.white.opacity(0.55))
                    Button("Import Photos") { showImport = true }
                        .buttonStyle(.bordered)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private var inspector: some View {
        VStack(spacing: 0) {
            HStack {
                Text(inspectorTitle)
                    .font(.headline)
                Spacer()
                Button { } label: {
                    Image(systemName: "ellipsis")
                }
                .buttonStyle(.plain)
            }
            .padding(14)
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    if selectedSection == .edit {
                        InspectorGroup(title: "Light") {
                            InspectorSlider(title: "Exposure", value: 0.0, range: -5...5)
                            InspectorSlider(title: "Contrast", value: 0.0, range: -100...100)
                            InspectorSlider(title: "Highlights", value: 0.0, range: -100...100)
                            InspectorSlider(title: "Shadows", value: 0.0, range: -100...100)
                            InspectorSlider(title: "Whites", value: 0.0, range: -100...100)
                            InspectorSlider(title: "Blacks", value: 0.0, range: -100...100)
                        }
                        InspectorGroup(title: "Color") {
                            InspectorSlider(title: "Temperature", value: 0.0, range: -100...100)
                            InspectorSlider(title: "Tint", value: 0.0, range: -100...100)
                            InspectorSlider(title: "Vibrance", value: 0.0, range: -100...100)
                            InspectorSlider(title: "Saturation", value: 0.0, range: -100...100)
                        }
                        InspectorGroup(title: "Detail") {
                            InspectorSlider(title: "Sharpness", value: 0.0, range: 0...100)
                            InspectorSlider(title: "Noise Reduction", value: 0.0, range: 0...100)
                        }
                    } else {
                        Text(selectedSection.description)
                            .font(.callout)
                            .foregroundStyle(.secondary)
                        ForEach(selectedSection.featureGroups, id: \.self) { group in
                            InspectorGroup(title: group) {
                                Text("Controls and options will be supplied by the LightCraft engine.")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                }
                .padding(14)
            }
        }
        .background(Color(red: 0.105, green: 0.108, blue: 0.116))
    }

    private var inspectorTitle: String {
        selectedSection == .edit ? "Adjustments" : selectedSection.title
    }

    private var filmstrip: some View {
        HStack(spacing: 10) {
            ForEach(0..<8, id: \.self) { _ in
                RoundedRectangle(cornerRadius: 5)
                    .fill(Color.white.opacity(0.055))
                    .overlay {
                        Image(systemName: "photo")
                            .foregroundStyle(.white.opacity(0.18))
                    }
                    .frame(width: 82, height: 82)
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .background(Color(red: 0.09, green: 0.092, blue: 0.10))
    }
}

private struct InspectorGroup<Content: View>: View {
    let title: String
    @ViewBuilder var content: Content
    @State private var expanded = true

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Button { expanded.toggle() } label: {
                HStack {
                    Text(title.uppercased())
                        .font(.caption.weight(.semibold))
                        .tracking(0.7)
                    Spacer()
                    Image(systemName: "chevron.down")
                        .font(.caption.weight(.semibold))
                        .rotationEffect(.degrees(expanded ? 0 : -90))
                }
                .foregroundStyle(.secondary)
            }
            .buttonStyle(.plain)
            if expanded { content }
        }
    }
}

private struct InspectorSlider: View {
    let title: String
    let value: Double
    let range: ClosedRange<Double>

    var body: some View {
        VStack(spacing: 5) {
            HStack {
                Text(title)
                Spacer()
                Text(value.formatted(.number.precision(.fractionLength(1))))
                    .monospacedDigit()
                    .foregroundStyle(.secondary)
            }
            .font(.caption)
            Slider(value: .constant(value), in: range)
                .tint(Color(red: 0.34, green: 0.62, blue: 0.96))
        }
    }
}

private struct CommandSearchSheet: View {
    @Environment(\.dismiss) private var dismiss
    @State private var query = ""

    var body: some View {
        NavigationStack {
            VStack {
                TextField("Search tools and commands", text: $query)
                    .textFieldStyle(.roundedBorder)
                    .padding()
                ContentUnavailableView("Command Browser", systemImage: "command", description: Text("The complete LightCraft command registry will populate this list through the Rust bridge."))
                Spacer()
            }
            .navigationTitle("Commands")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
    }
}

private enum WorkspaceSection: String, CaseIterable, Identifiable {
    case library, albums, people, map
    case edit, geometry, masks, retouch, presets
    case metadata, history, activity, settings

    var id: String { rawValue }
    var title: String {
        switch self {
        case .library: "Library"
        case .albums: "Albums"
        case .people: "People"
        case .map: "Map"
        case .edit: "Edit"
        case .geometry: "Crop & Geometry"
        case .masks: "Masks"
        case .retouch: "Retouch"
        case .presets: "Presets & Looks"
        case .metadata: "Metadata & Keywords"
        case .history: "Versions & History"
        case .activity: "Activity"
        case .settings: "Settings"
        }
    }
    var description: String {
        switch self {
        case .library: "Browse, filter, sort, rate and organize your photos."
        case .albums: "Create and manage albums and smart albums."
        case .people: "Review people, faces and named subjects."
        case .map: "Explore photos by location."
        case .edit: "Non-destructive photo adjustments."
        case .geometry: "Crop, straighten, perspective and transform."
        case .masks: "Create and refine local adjustments."
        case .retouch: "Remove distractions, repair and retouch."
        case .presets: "Save, apply and manage looks."
        case .metadata: "Manage keywords, captions and metadata."
        case .history: "Review edits, versions, undo and redo."
        case .activity: "Monitor background work and imports."
        case .settings: "Configure PhotoLight and LightCraft."
        }
    }
    var featureGroups: [String] {
        switch self {
        case .library: ["Browse", "Filters", "Sort", "Selection"]
        case .albums: ["Albums", "Smart Albums"]
        case .people: ["Face Detection", "People"]
        case .map: ["Locations", "Tracks"]
        case .edit: ["Light", "Color", "Effects", "Detail"]
        case .geometry: ["Crop", "Straighten", "Perspective", "Transform"]
        case .masks: ["Mask List", "Mask Adjustments", "Mask Effects"]
        case .retouch: ["Heal", "Clone", "Red Eye", "Remove"]
        case .presets: ["Presets", "LUTs", "Profiles"]
        case .metadata: ["Metadata", "Keywords", "XMP"]
        case .history: ["History", "Versions", "Undo & Redo"]
        case .activity: ["Background Tasks", "Imports", "Exports"]
        case .settings: ["General", "Performance", "AI Models", "Sync", "Shortcuts"]
        }
    }
}

private enum EditorTool: String, CaseIterable, Identifiable {
    case adjustments, crop, mask, heal, compare
    var id: String { rawValue }
    var title: String {
        switch self {
        case .adjustments: "Adjustments"
        case .crop: "Crop"
        case .mask: "Mask"
        case .heal: "Retouch"
        case .compare: "Before & After"
        }
    }
    var symbol: String {
        switch self {
        case .adjustments: "slider.horizontal.3"
        case .crop: "crop.rotate"
        case .mask: "circle.lefthalf.filled"
        case .heal: "bandage"
        case .compare: "rectangle.split.2x1"
        }
    }
}

#Preview {
    PhotoLightWorkspace()
}
