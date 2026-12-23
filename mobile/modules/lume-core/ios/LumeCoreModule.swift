import AVKit
import ExpoModulesCore
import Foundation
import MediaPlayer
import Network
import UIKit

public class LumeCoreModule: Module {
  private var coreInstance: LumeMobileCore?
  private let coreLock = NSLock()
  private let workerQueue = DispatchQueue(label: "com.lumemusic.core.worker", qos: .userInitiated, attributes: .concurrent)
  private var remoteCommandsConfigured = false
  private var routePickerView: AVRoutePickerView?

  private var pathMonitor: NWPathMonitor?
  private let networkQueue = DispatchQueue(label: "com.lumemusic.core.network", qos: .utility)
  private let networkLock = NSLock()
  private var lastIsOffline: Bool = false
  private var lastConnectionType: String = "unknown"
  private var lastIsExpensive: Bool = false
  private var lastIsConstrained: Bool = false
  private var hasNetworkSnapshot: Bool = false

  private func connectionType(from path: NWPath) -> String {
    if path.status != .satisfied {
      return "none"
    }
    if path.usesInterfaceType(.wifi) {
      return "wifi"
    }
    if path.usesInterfaceType(.cellular) {
      return "cellular"
    }
    if path.usesInterfaceType(.wiredEthernet) {
      return "wired"
    }
    return "other"
  }

  private func ensureNetworkMonitorStarted() {
    networkLock.lock()
    if pathMonitor != nil {
      networkLock.unlock()
      return
    }
    let monitor = NWPathMonitor()
    pathMonitor = monitor
    networkLock.unlock()

    monitor.pathUpdateHandler = { [weak self] path in
      guard let self else { return }
      let offline = path.status != .satisfied
      let connType = self.connectionType(from: path)
      let expensive = path.isExpensive
      let constrained = path.isConstrained

      self.networkLock.lock()
      let changed = !self.hasNetworkSnapshot
        || self.lastIsOffline != offline
        || self.lastConnectionType != connType
        || self.lastIsExpensive != expensive
        || self.lastIsConstrained != constrained
      self.lastIsOffline = offline
      self.lastConnectionType = connType
      self.lastIsExpensive = expensive
      self.lastIsConstrained = constrained
      self.hasNetworkSnapshot = true
      self.networkLock.unlock()

      if changed {
        DispatchQueue.main.async { [weak self] in
          self?.sendEvent("onNetworkStatusChange", [
            "isOffline": offline,
            "connectionType": connType,
            "isExpensive": expensive,
            "isConstrained": constrained,
            "ready": true,
          ])
        }
      }
    }
    monitor.start(queue: networkQueue)
  }

  private func stopNetworkMonitor() {
    networkLock.lock()
    let monitor = pathMonitor
    pathMonitor = nil
    networkLock.unlock()
    monitor?.cancel()
  }

  private func currentNetworkSnapshot() -> [String: Any] {
    ensureNetworkMonitorStarted()
    networkLock.lock()
    let offline = lastIsOffline
    let connType = lastConnectionType
    let expensive = lastIsExpensive
    let constrained = lastIsConstrained
    let ready = hasNetworkSnapshot
    networkLock.unlock()
    return [
      "isOffline": offline,
      "connectionType": connType,
      "isExpensive": expensive,
      "isConstrained": constrained,
      "ready": ready,
    ]
  }

  private func getCore() throws -> LumeMobileCore {
    coreLock.lock()
    defer { coreLock.unlock() }

    if let existing = coreInstance {
      return existing
    }

    let fm = FileManager.default
    let appSupport = try fm.url(
      for: .applicationSupportDirectory,
      in: .userDomainMask,
      appropriateFor: nil,
      create: true
    ).appendingPathComponent("LumeMusic", isDirectory: true)
    let caches = try fm.url(
      for: .cachesDirectory,
      in: .userDomainMask,
      appropriateFor: nil,
      create: true
    ).appendingPathComponent("LumeMusic", isDirectory: true)

    try fm.createDirectory(at: appSupport, withIntermediateDirectories: true)
    try fm.createDirectory(at: caches, withIntermediateDirectories: true)

    let created = try LumeMobileCore(dataDir: appSupport.path, cacheDir: caches.path)
    coreInstance = created
    return created
  }

  private func runAsync(_ promise: Promise, _ work: @escaping (LumeMobileCore) throws -> String) {
    workerQueue.async {
      do {
        let core = try self.getCore()
        let result = try work(core)
        promise.resolve(result)
      } catch {
        promise.reject("LUME_CORE_ERROR", error.localizedDescription)
      }
    }
  }

  private func runAsyncDouble(_ promise: Promise, _ work: @escaping (LumeMobileCore) throws -> Double) {
    workerQueue.async {
      do {
        let core = try self.getCore()
        let result = try work(core)
        promise.resolve(result)
      } catch {
        promise.reject("LUME_CORE_ERROR", error.localizedDescription)
      }
    }
  }

  private func runAsyncVoid(_ promise: Promise, _ work: @escaping (LumeMobileCore) throws -> Void) {
    workerQueue.async {
      do {
        let core = try self.getCore()
        try work(core)
        promise.resolve(nil)
      } catch {
        promise.reject("LUME_CORE_ERROR", error.localizedDescription)
      }
    }
  }

  public func definition() -> ModuleDefinition {
    Name("LumeCore")

    Events("onRemoteNextTrack", "onRemotePreviousTrack", "onNetworkStatusChange")

    OnCreate {
      self.ensureNetworkMonitorStarted()
    }

    OnDestroy {
      self.stopNetworkMonitor()
    }

    Function("getNetworkStatus") { () -> [String: Any] in
      return self.currentNetworkSnapshot()
    }

    Function("enableNetworkMonitor") {
      self.ensureNetworkMonitorStarted()
      self.networkLock.lock()
      let offline = self.lastIsOffline
      let connType = self.lastConnectionType
      let expensive = self.lastIsExpensive
      let constrained = self.lastIsConstrained
      let ready = self.hasNetworkSnapshot
      self.networkLock.unlock()
      if ready {
        DispatchQueue.main.async { [weak self] in
          self?.sendEvent("onNetworkStatusChange", [
            "isOffline": offline,
            "connectionType": connType,
            "isExpensive": expensive,
            "isConstrained": constrained,
            "ready": true,
          ])
        }
      }
    }

    Function("setKeepScreenAwake") { (enabled: Bool) in
      DispatchQueue.main.async {
        UIApplication.shared.isIdleTimerDisabled = enabled
      }
    }

    Function("showAudioRoutePicker") {
      DispatchQueue.main.async {
        let picker: AVRoutePickerView
        if let existing = self.routePickerView {
          picker = existing
        } else {
          let created = AVRoutePickerView(frame: CGRect(x: -100, y: -100, width: 1, height: 1))
          created.prioritizesVideoDevices = false
          self.routePickerView = created
          picker = created
        }
        if picker.superview == nil {
          let window = UIApplication.shared.connectedScenes
            .compactMap { $0 as? UIWindowScene }
            .flatMap { $0.windows }
            .first { $0.isKeyWindow }
          window?.addSubview(picker)
        }
        for subview in picker.subviews {
          if let btn = subview as? UIButton {
            btn.sendActions(for: .touchUpInside)
            break
          }
        }
      }
    }

    Function("enableRemoteTrackCommands") {
      DispatchQueue.main.async {
        if self.remoteCommandsConfigured {
          return
        }
        self.remoteCommandsConfigured = true
        let center = MPRemoteCommandCenter.shared()

        center.nextTrackCommand.isEnabled = true
        center.nextTrackCommand.addTarget { [weak self] _ in
          self?.sendEvent("onRemoteNextTrack", [:])
          return .success
        }

        center.previousTrackCommand.isEnabled = true
        center.previousTrackCommand.addTarget { [weak self] _ in
          self?.sendEvent("onRemotePreviousTrack", [:])
          return .success
        }
      }
    }

    AsyncFunction("healthCheck") { (promise: Promise) in
      self.runAsync(promise) { core in
        try core.healthCheckJson()
      }
    }

    AsyncFunction("resolvePlayableTrack") { (trackJson: String, forceRematch: Bool, promise: Promise) in
      self.runAsync(promise) { core in
        try core.resolvePlayableTrackJson(trackJson: trackJson, forceRematch: forceRematch)
      }
    }

    AsyncFunction("downloadTrackOffline") { (trackJson: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.downloadTrackOfflineJson(trackJson: trackJson)
      }
    }

    AsyncFunction("listOfflineTracks") { (promise: Promise) in
      self.runAsync(promise) { core in
        try core.listOfflineTracksJson()
      }
    }

    AsyncFunction("deleteOfflineTrack") { (trackUid: String, promise: Promise) in
      self.runAsyncVoid(promise) { core in
        try core.deleteOfflineTrack(trackUid: trackUid)
      }
    }

    AsyncFunction("offlineStorageBytes") { (promise: Promise) in
      self.runAsyncDouble(promise) { core in
        Double(try core.offlineStorageBytes())
      }
    }

    AsyncFunction("searchYtm") { (query: String, limit: Int, promise: Promise) in
      let cap = UInt32(max(1, min(limit, 50)))
      self.runAsync(promise) { core in
        try core.searchYtmJson(query: query, limit: cap)
      }
    }

    AsyncFunction("getCharts") { (indonesia: Bool, limit: Int, forceRefresh: Bool, promise: Promise) in
      let cap = UInt32(max(1, min(limit, 50)))
      self.runAsync(promise) { core in
        try core.getChartsJson(indonesia: indonesia, limit: cap, forceRefresh: forceRefresh)
      }
    }

    AsyncFunction("getArtistProfile") { (artistId: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.getArtistProfileJson(artistId: artistId)
      }
    }

    AsyncFunction("getAlbumDetail") { (albumId: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.getAlbumDetailJson(albumId: albumId)
      }
    }

    AsyncFunction("getYtmPlaylistDetail") { (playlistId: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.getYtmPlaylistDetailJson(playlistId: playlistId)
      }
    }

    AsyncFunction("listPlaylists") { (promise: Promise) in
      self.runAsync(promise) { core in
        try core.listPlaylistsJson()
      }
    }

    AsyncFunction("createPlaylist") { (name: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.createPlaylistJson(name: name)
      }
    }

    AsyncFunction("deletePlaylist") { (playlistId: String, promise: Promise) in
      self.runAsyncVoid(promise) { core in
        try core.deletePlaylist(playlistId: playlistId)
      }
    }

    AsyncFunction("getPlaylistTracks") { (playlistId: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.getPlaylistTracksJson(playlistId: playlistId)
      }
    }

    AsyncFunction("addTrackToPlaylist") { (playlistId: String, trackJson: String, promise: Promise) in
      self.runAsyncVoid(promise) { core in
        try core.addTrackToPlaylist(playlistId: playlistId, trackJson: trackJson)
      }
    }

    AsyncFunction("removeTrackFromPlaylist") { (playlistId: String, position: Int, promise: Promise) in
      let pos = UInt32(max(0, position))
      self.runAsyncVoid(promise) { core in
        try core.removeTrackFromPlaylist(playlistId: playlistId, position: pos)
      }
    }

    AsyncFunction("reorderPlaylistTrack") { (playlistId: String, fromPos: Int, toPos: Int, promise: Promise) in
      let from = UInt32(max(0, fromPos))
      let to = UInt32(max(0, toPos))
      self.runAsyncVoid(promise) { core in
        try core.reorderPlaylistTrack(playlistId: playlistId, fromPos: from, toPos: to)
      }
    }

    AsyncFunction("setTrackLiked") { (trackJson: String, liked: Bool, promise: Promise) in
      self.runAsyncVoid(promise) { core in
        try core.setTrackLiked(trackJson: trackJson, liked: liked)
      }
    }

    AsyncFunction("listLikedTracks") { (promise: Promise) in
      self.runAsync(promise) { core in
        try core.listLikedTracksJson()
      }
    }

    AsyncFunction("recordPlayHistory") { (trackJson: String, promise: Promise) in
      self.runAsyncVoid(promise) { core in
        try core.recordPlayHistory(trackJson: trackJson)
      }
    }

    AsyncFunction("listRecentTracks") { (limit: Int, promise: Promise) in
      let cap = UInt32(max(1, min(limit, 100)))
      self.runAsync(promise) { core in
        try core.listRecentTracksJson(limit: cap)
      }
    }

    AsyncFunction("fetchLyrics") { (trackJson: String, forceRefresh: Bool, promise: Promise) in
      self.runAsync(promise) { core in
        try core.fetchLyricsJson(trackJson: trackJson, forceRefresh: forceRefresh)
      }
    }

    AsyncFunction("beginSpotifyMobileAuth") { (clientId: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.beginSpotifyMobileAuthJson(clientId: clientId)
      }
    }

    AsyncFunction("exchangeSpotifyMobileCode") { (clientId: String, code: String, codeVerifier: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.exchangeSpotifyMobileCodeJson(
          clientId: clientId,
          code: code,
          codeVerifier: codeVerifier
        )
      }
    }

    AsyncFunction("refreshSpotifyToken") { (clientId: String, tokenJson: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.refreshSpotifyTokenJson(clientId: clientId, tokenJson: tokenJson)
      }
    }

    AsyncFunction("syncSpotifyLibrary") { (accessToken: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.syncSpotifyLibraryJson(accessToken: accessToken)
      }
    }

    AsyncFunction("importSpotifyPlaylistUrl") { (url: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.importSpotifyPlaylistUrlJson(url: url)
      }
    }

    AsyncFunction("rematchSpotifyTrack") { (spotifyTrackId: String, ytVideoId: String, promise: Promise) in
      self.runAsyncVoid(promise) { core in
        try core.rematchSpotifyTrack(spotifyTrackId: spotifyTrackId, ytVideoId: ytVideoId)
      }
    }

    AsyncFunction("renamePlaylist") { (playlistId: String, newName: String, promise: Promise) in
      self.runAsyncVoid(promise) { core in
        try core.renamePlaylist(playlistId: playlistId, newName: newName)
      }
    }

    AsyncFunction("importYtmPlaylistUrl") { (urlOrId: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.importYtmPlaylistUrlJson(urlOrId: urlOrId)
      }
    }

    AsyncFunction("importExportifyCsv") { (csvText: String, playlistName: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.importExportifyCsvJson(csvText: csvText, playlistName: playlistName)
      }
    }

    AsyncFunction("importLocalAudioFile") { (sourceUriOrPath: String, fileName: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.importLocalAudioFileJson(sourceUriOrPath: sourceUriOrPath, fileName: fileName)
      }
    }

    AsyncFunction("listLocalTracks") { (promise: Promise) in
      self.runAsync(promise) { core in
        try core.listLocalTracksJson()
      }
    }

    AsyncFunction("searchLocalTracks") { (query: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.searchLocalTracksJson(query: query)
      }
    }

    AsyncFunction("clearAllOfflineTracks") { (promise: Promise) in
      self.runAsyncVoid(promise) { core in
        try core.clearAllOfflineTracks()
      }
    }

    AsyncFunction("searchSpotifyCatalog") { (accessToken: String, query: String, limit: Int, promise: Promise) in
      let cap = UInt32(max(1, min(limit, 30)))
      self.runAsync(promise) { core in
        try core.searchSpotifyCatalogJson(accessToken: accessToken, query: query, limit: cap)
      }
    }

    AsyncFunction("extractPalette") { (artworkRef: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.extractPaletteJson(artworkRef: artworkRef)
      }
    }

    AsyncFunction("enrichSpotifyArtwork") { (tracksJson: String, maxBatch: Int, promise: Promise) in
      let cap = UInt32(max(1, min(maxBatch, 48)))
      self.runAsync(promise) { core in
        try core.enrichSpotifyArtworkJson(tracksJson: tracksJson, maxBatch: cap)
      }
    }

    AsyncFunction("listPlaylistOfflineCounts") { (promise: Promise) in
      self.runAsync(promise) { core in
        try core.listPlaylistOfflineCountsJson()
      }
    }

    AsyncFunction("getSpotifyCharts") { (indonesia: Bool, limit: Int, forceRefresh: Bool, promise: Promise) in
      let cap = UInt32(max(1, min(limit, 50)))
      self.runAsync(promise) { core in
        try core.getSpotifyChartsJson(indonesia: indonesia, limit: cap, forceRefresh: forceRefresh)
      }
    }

    AsyncFunction("getSpotifyArtistProfile") { (artistId: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.getSpotifyArtistProfileJson(artistId: artistId)
      }
    }

    AsyncFunction("getSpotifyAlbumDetail") { (albumId: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.getSpotifyAlbumDetailJson(albumId: albumId)
      }
    }

    AsyncFunction("getSpotifyRemotePlaylistDetail") { (playlistIdOrUrl: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.getSpotifyRemotePlaylistDetailJson(playlistIdOrUrl: playlistIdOrUrl)
      }
    }

    AsyncFunction("resolveArtistByName") { (artistName: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.resolveArtistByNameJson(artistName: artistName)
      }
    }

    AsyncFunction("backfillOfflineCovers") { (maxBatch: Int, promise: Promise) in
      let cap = UInt32(max(0, min(maxBatch, 60)))
      self.runAsync(promise) { core in
        try core.backfillOfflineCoversJson(maxBatch: cap)
      }
    }

    AsyncFunction("getSmartShuffleRecommendations") { (seedTracksJson: String, excludeTracksJson: String, limit: Int, promise: Promise) in
      let cap = UInt32(max(1, min(limit, 30)))
      self.runAsync(promise) { core in
        try core.getSmartShuffleRecommendationsJson(
          seedTracksJson: seedTracksJson,
          excludeTracksJson: excludeTracksJson,
          limit: cap
        )
      }
    }

    AsyncFunction("setAudioQuality") { (quality: String, promise: Promise) in
      self.runAsyncVoid(promise) { core in
        try core.setAudioQuality(quality: quality)
      }
    }

    AsyncFunction("streamCacheStats") { (promise: Promise) in
      self.runAsync(promise) { core in
        try core.streamCacheStatsJson()
      }
    }

    AsyncFunction("clearStreamCache") { (promise: Promise) in
      self.runAsyncVoid(promise) { core in
        try core.clearStreamCache()
      }
    }

    AsyncFunction("generateSyncCode") { (relayUrl: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.generateSyncCode(relayUrl: relayUrl)
      }
    }

    AsyncFunction("parseSyncCode") { (syncCode: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.parseSyncCodeJson(syncCode: syncCode)
      }
    }

    AsyncFunction("syncPlaylistsCloud") { (syncCode: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.syncPlaylistsCloudJson(syncCode: syncCode)
      }
    }

    AsyncFunction("syncPlaylistsCloudWithMode") { (syncCode: String, mode: String, promise: Promise) in
      self.runAsync(promise) { core in
        try core.syncPlaylistsCloudWithModeJson(syncCode: syncCode, mode: mode)
      }
    }
  }
}
