import Foundation
import Testing
@testable import OpenVoice

struct ModelDiscoveryStateTests {
    @Test func browsingOrSearchingDisablesSave() {
        #expect(ModelDiscoveryState.saveDisabled(stageLocked: false, query: ""))
        #expect(ModelDiscoveryState.saveDisabled(stageLocked: false, query: "gpt"))
    }

    @Test func closingThePickerRestoresSaveUnlessTheStageIsLocked() {
        // Selection and Hide list both clear query in StageEndpointEditor.
        #expect(!ModelDiscoveryState.saveDisabled(stageLocked: false, query: nil))
        #expect(ModelDiscoveryState.saveDisabled(stageLocked: true, query: nil))
    }

    @Test func aNewListNeedsARequestAndACompletedListDoesNot() {
        var discovery = ModelDiscoveryState()
        #expect(discovery.request(connectionReady: false) == nil)
        #expect(discovery.request(connectionReady: true) == discovery.id)
        discovery.finish(.success(.init(ids: ["first"], warning: nil)), for: discovery.id)
        #expect(discovery.request(connectionReady: true) == nil)
        #expect(discovery.result == .success(.init(ids: ["first"], warning: nil)))

        discovery = ModelDiscoveryState()
        #expect(discovery.request(connectionReady: true) == discovery.id)
    }

    @Test func aConnectionEditOrRefreshRejectsEarlierResults() {
        var discovery = ModelDiscoveryState()
        let original = discovery.id
        discovery.finish(.success(.init(ids: ["original"], warning: nil)), for: original)
        #expect(discovery.result == .success(.init(ids: ["original"], warning: nil)))

        discovery = ModelDiscoveryState()
        let edited = discovery.id
        discovery.finish(.failure(.authentication), for: original)
        #expect(discovery.result == nil)

        discovery = ModelDiscoveryState()
        discovery.finish(.success(.init(ids: ["older"], warning: .authentication)), for: edited)
        discovery.finish(.failure(.network), for: original)
        #expect(discovery.result == nil)
        discovery.finish(.success(.init(ids: ["current"], warning: .network)), for: discovery.id)
        #expect(discovery.result == .success(.init(ids: ["current"], warning: .network)))
    }

    @Test func oneStageCannotChangeTheOtherStagesResults() {
        var text = ModelDiscoveryState()
        var translation = ModelDiscoveryState()
        text.finish(.success(.init(ids: ["text"], warning: nil)), for: text.id)
        translation.finish(.success(.init(ids: ["translation"], warning: nil)), for: translation.id)
        text = ModelDiscoveryState()
        text.finish(.failure(.network), for: text.id)
        #expect(translation.result == .success(.init(ids: ["translation"], warning: nil)))
    }

    @Test(arguments: [CloudModels.Failure.authentication, .network, .emptyList, .unsupported])
    func discoveryFailuresKeepManualIDsAvailable(_ failure: CloudModels.Failure) {
        var draft = EndpointDraft(saved: nil, key: "")
        draft.url = "http://127.0.0.1:11434"
        draft.model = " known/model "
        var discovery = ModelDiscoveryState()
        discovery.finish(.failure(failure), for: discovery.id)
        #expect(discovery.result == .failure(failure))
        #expect(discovery.request(connectionReady: true) == nil)
        #expect(StageEndpoints.modelForSave(draft.model, exactID: nil) == "known/model")
    }

    @Test func searchingAndSavingDistinguishesCanonicallyEquivalentModelIDs() throws {
        let first = " vendor/caf\u{00E9} ", second = " vendor/cafe\u{0301} "
        #expect(first == second)
        #expect(HostSupervisor.sameEnvironment(["OPENVOICE_ASR_MODEL": first], ["OPENVOICE_ASR_MODEL": first]))
        #expect(!HostSupervisor.sameEnvironment(["OPENVOICE_ASR_MODEL": first], ["OPENVOICE_ASR_MODEL": second]))
        let ids = ModelDiscoveryState.matching([first, "other", second], search: " VENDOR/ ")
        #expect(ids == [Data(first.utf8), Data(second.utf8)])
        #expect(Set(ids).count == 2)
        #expect(ModelDiscoveryState.matching([first, second], search: "missing").isEmpty)

        for id in ids {
            let selected = String(decoding: id, as: UTF8.self)
            let model = StageEndpoints.modelForSave(selected, exactID: id)
            let endpoint = StageEndpoint(url: "https://api.example.com", model: model, consentedHost: "api.example.com")
            let saved = try JSONDecoder().decode(StageEndpoint.self, from: JSONEncoder().encode(endpoint))
            let reopened = EndpointDraft(saved: saved, key: "")
            #expect(Data(reopened.model.utf8) == id)
            #expect(Data(StageEndpoints.modelForSave(reopened.model, exactID: Data(saved.model.utf8)).utf8) == id)
            for (stage, key) in [(Stage.asr, "ASR"), (.llm, "LLM"), (.mt, "MT")] {
                let environment = StageEndpoints.environment([stage: saved], keys: { _ in nil })
                let routedModel = try #require(environment["OPENVOICE_\(key)_MODEL"])
                #expect(Data(routedModel.utf8) == id)
            }
        }
        let edited = StageEndpoints.modelForSave(second, exactID: Data(first.utf8))
        #expect(Data(edited.utf8) == Data("vendor/cafe\u{0301}".utf8))
    }

    @Test func aCancelledTaskCannotPublishEvenWithTheCurrentID() async {
        let task = Task {
            var discovery = ModelDiscoveryState()
            withUnsafeCurrentTask { $0?.cancel() }
            discovery.finish(.success(.init(ids: ["cancelled"], warning: .network)), for: discovery.id)
            return discovery.result
        }
        #expect(await task.value == nil)
    }
}
