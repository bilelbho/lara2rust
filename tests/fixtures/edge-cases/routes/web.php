<?php

use App\Http\Controllers\DavController;
use App\Http\Controllers\TagController;
use App\Http\Controllers\TypeController;
use Illuminate\Support\Facades\Route;

Route::get('/types', [TypeController::class, 'index']);
Route::post('/tags', [TagController::class, 'store']);

// WebDAV uses extension methods.
Route::match(['propfind'], '/dav', [DavController::class, 'show']);
Route::match(['propfind', 'get'], '/dav/{path}', [DavController::class, 'show']);

Route::prefix('legacy')->group(function () {
    // These routes moved to the API.
});
