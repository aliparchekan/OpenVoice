import SwiftUI

/// The OpenVoice window's root view: one tabbed window instead of separate
/// dialogs, so vocabulary, history, models and settings live in one place
/// the user can move between without reopening anything.
struct MainWindowView: View {
    // tr() reads AppSettings.shared.appLanguage directly; without observing
    // it here, the tab labels below wouldn't redraw when the language changes.
    @ObservedObject private var settings = AppSettings.shared

    var body: some View {
        // A TabView as a Window's root takes over the title bar with its tab
        // bar on macOS, leaving the window title blank, so the product name
        // goes in the content, above the TabView, visible on every tab.
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                BrandIconView(size: 24)
                Text("OpenVoice")
                    .font(.title2.bold())
            }
            .padding([.horizontal, .top], 20)
            .padding(.bottom, 12)

            TabView {
                VocabularyView()
                    .tabItem { Label(tr("Vocabulary", "词库"), systemImage: "text.book.closed") }

                HistoryView()
                    .tabItem { Label(tr("History", "历史"), systemImage: "clock.arrow.circlepath") }

                NotesAndToolsView()
                    .tabItem { Label(tr("Notes & Tools", "笔记与工具"), systemImage: "books.vertical") }

                ModelsView()
                    .tabItem { Label(tr("Model", "模型"), systemImage: "cpu") }

                SettingsView()
                    .tabItem { Label(tr("Settings", "设置"), systemImage: "gearshape") }

                if settings.agentTalk {  // Settings → Labs
                    TalkTab()
                        .tabItem { Label(tr("Talk", "对话"), systemImage: "waveform") }
                }
            }
        }
        .frame(minWidth: 480, minHeight: 400)
        // So OnboardingView can find this window by reference instead of
        // guessing at the scene's NSWindow.identifier.
        .background(WindowAccessor { KnownWindows.shared.settings = $0 })
    }
}
